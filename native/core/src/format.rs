use std::{cmp::Reverse, fmt};

/// Tamaños y fps que se ofrecen cuando el driver anuncia un rango en vez de una lista.
const COMMON_SIZES: [(i32, i32); 7] = [
    (3840, 2160),
    (2560, 1440),
    (1920, 1080),
    (1280, 720),
    (1024, 768),
    (720, 480),
    (640, 480),
];
const COMMON_RATES: [(i32, i32); 8] = [
    (120, 1),
    (60, 1),
    (60000, 1001),
    (50, 1),
    (30, 1),
    (30000, 1001),
    (25, 1),
    (24, 1),
];
/// Por debajo de esto un formato no se elige por defecto aunque tenga más resolución.
const SMOOTH_FPS: f64 = 23.9;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Codec {
    Jpeg,
    /// Formato de píxel de GStreamer: YUY2, NV12, P010_10LE...
    Raw(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFormat {
    pub width: i32,
    pub height: i32,
    /// Fracción exacta: 59.94 fps es 60000/1001.
    pub fps: (i32, i32),
    pub codec: Codec,
}

impl VideoFormat {
    pub fn rate(&self) -> f64 {
        f64::from(self.fps.0) / f64::from(self.fps.1)
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Cambia la resolución conservando los fps y el códec, o lo más parecido que haya.
    pub fn with_size(&self, formats: &[Self], size: (i32, i32)) -> Option<Self> {
        self.closest(formats.iter().filter(|f| f.size() == size))
    }

    /// Cambia los fps conservando la resolución y, si se puede, el códec.
    pub fn with_rate(&self, formats: &[Self], fps: (i32, i32)) -> Option<Self> {
        self.closest(
            formats
                .iter()
                .filter(|f| f.size() == self.size() && f.fps == fps),
        )
    }

    fn closest<'a>(&self, candidates: impl Iterator<Item = &'a Self>) -> Option<Self> {
        candidates
            .min_by_key(|f| {
                let distance = ((f.rate() - self.rate()).abs() * 1000.0) as i64;
                (distance, f.codec != self.codec)
            })
            .cloned()
    }

    pub fn caps(&self) -> gst::Caps {
        let builder = match &self.codec {
            Codec::Jpeg => gst::Caps::builder("image/jpeg"),
            Codec::Raw(format) => gst::Caps::builder("video/x-raw").field("format", format),
        };
        builder
            .field("width", self.width)
            .field("height", self.height)
            .field("framerate", gst::Fraction::new(self.fps.0, self.fps.1))
            .build()
    }

    /// Extrae los formatos que el motor sabe manejar, del mejor al peor.
    pub fn from_caps(caps: &gst::CapsRef) -> Vec<Self> {
        let mut formats = Vec::new();
        for (structure, features) in caps.iter_with_features() {
            // DMABuf y entrelazado se anuncian aparte; su variante normal ya está en la lista.
            if !features.is_equal(gst::CAPS_FEATURES_MEMORY_SYSTEM_MEMORY.as_ref()) {
                continue;
            }
            let codecs: Vec<Codec> = match structure.name().as_str() {
                "image/jpeg" => vec![Codec::Jpeg],
                "video/x-raw" => strings(structure, "format")
                    .into_iter()
                    .map(Codec::Raw)
                    .collect(),
                _ => continue,
            };
            for codec in codecs {
                for (width, height) in sizes(structure) {
                    for fps in rates(structure) {
                        let format = Self {
                            width,
                            height,
                            fps,
                            codec: codec.clone(),
                        };
                        if !formats.contains(&format) {
                            formats.push(format);
                        }
                    }
                }
            }
        }
        formats.sort_by_key(|f| Reverse(f.preference()));
        formats
    }

    /// Fluidez mínima, resolución, fps y, a igualdad, sin comprimir.
    fn preference(&self) -> (bool, i64, i64, bool) {
        (
            self.rate() >= SMOOTH_FPS,
            i64::from(self.width) * i64::from(self.height),
            (self.rate() * 1000.0) as i64,
            self.codec != Codec::Jpeg,
        )
    }
}

impl fmt::Display for VideoFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fps = rate_label(self.fps);
        write!(
            f,
            "{}x{} · {fps} fps · {}",
            self.width, self.height, self.codec
        )
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Codec::Jpeg => write!(f, "MJPEG"),
            Codec::Raw(format) => write!(f, "{format}"),
        }
    }
}

/// "60" o "59.94".
pub fn rate_label((numerator, denominator): (i32, i32)) -> String {
    if numerator % denominator == 0 {
        (numerator / denominator).to_string()
    } else {
        format!("{:.2}", f64::from(numerator) / f64::from(denominator))
    }
}

/// Opciones para elegir un formato por partes: cada lista depende de lo elegido en la anterior.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormatMenu {
    pub sizes: Vec<(i32, i32)>,
    pub rates: Vec<(i32, i32)>,
    pub codecs: Vec<Codec>,
}

impl FormatMenu {
    pub fn new(formats: &[VideoFormat], current: &VideoFormat) -> Self {
        let mut menu = Self::default();
        for format in formats {
            push_new(&mut menu.sizes, format.size());
            if format.size() == current.size() {
                push_new(&mut menu.rates, format.fps);
                if format.fps == current.fps {
                    push_new(&mut menu.codecs, format.codec.clone());
                }
            }
        }
        menu.sizes
            .sort_by_key(|&(w, h)| Reverse(i64::from(w) * i64::from(h)));
        menu
    }
}

fn push_new<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn strings(s: &gst::StructureRef, field: &str) -> Vec<String> {
    if let Ok(value) = s.get::<String>(field) {
        return vec![value];
    }
    s.get::<gst::List>(field)
        .map(|list| list.iter().filter_map(|v| v.get::<String>().ok()).collect())
        .unwrap_or_default()
}

fn sizes(s: &gst::StructureRef) -> Vec<(i32, i32)> {
    // GStreamer agrupa tamaños que comparten un lado: width={720,640}, height=480.
    let listed = |field: &str| match s.get::<i32>(field) {
        Ok(value) => vec![value],
        Err(_) => s
            .get::<gst::List>(field)
            .map(|list| list.iter().filter_map(|v| v.get::<i32>().ok()).collect())
            .unwrap_or_default(),
    };
    let (widths, heights) = (listed("width"), listed("height"));
    if !widths.is_empty() && !heights.is_empty() {
        return widths
            .iter()
            .flat_map(|&w| heights.iter().map(move |&h| (w, h)))
            .collect();
    }
    let accepts = |field: &str, listed: &[i32], n: i32| {
        listed.contains(&n)
            || s.get::<gst::IntRange<i32>>(field)
                .is_ok_and(|r| r.min() <= n && n <= r.max() && (n - r.min()) % r.step() == 0)
    };
    COMMON_SIZES
        .into_iter()
        .filter(|&(w, h)| accepts("width", &widths, w) && accepts("height", &heights, h))
        .collect()
}

fn rates(s: &gst::StructureRef) -> Vec<(i32, i32)> {
    let pair = |f: gst::Fraction| (f.numer(), f.denom());
    if let Ok(rate) = s.get::<gst::Fraction>("framerate") {
        return vec![pair(rate)];
    }
    if let Ok(list) = s.get::<gst::List>("framerate") {
        return list
            .iter()
            .filter_map(|v| v.get::<gst::Fraction>().ok())
            .map(pair)
            .collect();
    }
    let Ok(range) = s.get::<gst::FractionRange>("framerate") else {
        return Vec::new();
    };
    COMMON_RATES
        .into_iter()
        .filter(|&(n, d)| {
            let rate = gst::Fraction::new(n, d);
            range.min() <= rate && rate <= range.max()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn parse(caps: &str) -> Vec<VideoFormat> {
        gst::init().unwrap();
        VideoFormat::from_caps(&gst::Caps::from_str(caps).unwrap())
    }

    #[test]
    fn keeps_fractional_rates() {
        let formats = parse("image/jpeg,width=1920,height=1080,framerate={(fraction)60000/1001}");
        assert_eq!(formats[0].fps, (60000, 1001));
        assert_eq!(formats[0].to_string(), "1920x1080 · 59.94 fps · MJPEG");
    }

    #[test]
    fn default_is_the_largest_smooth_format() {
        let formats = parse(
            "video/x-raw,format=YUY2,width=1920,height=1080,framerate=5/1;\
             image/jpeg,width=1920,height=1080,framerate={(fraction)30/1,(fraction)25/1};\
             image/jpeg,width=1280,height=720,framerate=60/1",
        );
        assert_eq!(formats.len(), 4);
        assert_eq!((formats[0].width, formats[0].fps), (1920, (30, 1)));
        assert_eq!(formats[3].fps, (5, 1));
    }

    #[test]
    fn expands_ranges_and_skips_special_memory() {
        let formats = parse(
            "video/x-raw,format=NV12,width=[16,1920],height=[16,1080],framerate=[1/1,30/1];\
             video/x-raw(memory:DMABuf),format=DMA_DRM,width=3840,height=2160,framerate=60/1",
        );
        assert!(formats.iter().all(|f| f.width <= 1920 && f.rate() <= 30.0));
        assert!(
            formats
                .iter()
                .any(|f| f.width == 1920 && f.fps == (30000, 1001))
        );
    }

    #[test]
    fn reads_sizes_grouped_by_gstreamer() {
        let formats = parse("image/jpeg,width={720,640},height=480,framerate=60/1");
        let sizes: Vec<_> = formats.iter().map(|f| (f.width, f.height)).collect();
        assert_eq!(sizes, [(720, 480), (640, 480)]);
    }

    #[test]
    fn choosing_by_parts_keeps_what_it_can() {
        let formats = parse(
            "image/jpeg,width=1920,height=1080,framerate={(fraction)60/1,(fraction)30/1};\
             image/jpeg,width=1280,height=720,framerate={(fraction)60/1,(fraction)50/1,(fraction)30/1};\
             video/x-raw,format=YUY2,width=1280,height=720,framerate={(fraction)30/1,(fraction)10/1};\
             video/x-raw,format=YUY2,width=1920,height=1080,framerate=5/1",
        );
        let full_hd = formats[0].with_rate(&formats, (30, 1)).unwrap();
        let menu = FormatMenu::new(&formats, &full_hd);
        assert_eq!(menu.sizes, [(1920, 1080), (1280, 720)]);
        assert_eq!(menu.rates, [(60, 1), (30, 1), (5, 1)]);
        assert_eq!(menu.codecs, [Codec::Jpeg]);

        // A 720p30 también hay YUY2, pero se mantiene MJPEG.
        let hd = full_hd.with_size(&formats, (1280, 720)).unwrap();
        assert_eq!((hd.fps, &hd.codec), ((30, 1), &Codec::Jpeg));
        assert_eq!(FormatMenu::new(&formats, &hd).codecs.len(), 2);

        // Sin el mismo códec o los mismos fps, se toma lo más cercano.
        let slow = hd.with_rate(&formats, (10, 1)).unwrap();
        assert_eq!(slow.codec, Codec::Raw("YUY2".into()));
        assert_eq!(slow.with_size(&formats, (1920, 1080)).unwrap().fps, (5, 1));
    }

    #[test]
    fn caps_round_trip() {
        let format = parse("video/x-raw,format=YUY2,width=640,height=480,framerate=30/1").remove(0);
        assert_eq!(VideoFormat::from_caps(&format.caps()), [format]);
    }
}
