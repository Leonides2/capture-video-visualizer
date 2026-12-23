//! Recuerda lo último que se usó, en un archivo `clave=valor` por usuario.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use capture_core::{AudioChoice, Codec, Preferences, VideoFormat};

pub struct Settings {
    path: PathBuf,
    saved: Option<Preferences>,
}

impl Settings {
    /// `None` si el sistema no indica dónde guardar la configuración.
    pub fn open() -> Option<Self> {
        let path = config_dir()?
            .join("capture-video-visualizer")
            .join("settings.txt");
        // Sin archivo, o con uno dañado, se arranca como la primera vez.
        let saved = fs::read_to_string(&path).ok().and_then(|t| parse(&t));
        Some(Self { path, saved })
    }

    pub fn saved(&self) -> Option<Preferences> {
        self.saved.clone()
    }

    /// Solo escribe si algo cambió.
    pub fn save(&mut self, current: Preferences) {
        if self.saved.as_ref() == Some(&current) {
            return;
        }
        if let Err(error) = self.write(&current) {
            eprintln!("No se guardó la configuración: {error:#}");
        }
        // Aunque falle: repetir el mismo error cada segundo no ayuda.
        self.saved = Some(current);
    }

    fn write(&self, current: &Preferences) -> Result<()> {
        fs::create_dir_all(self.path.parent().context("Ruta sin carpeta")?)?;
        // Un corte a media escritura no debe dejar el archivo incompleto.
        let partial = self.path.with_extension("tmp");
        fs::write(&partial, render(current))?;
        fs::rename(&partial, &self.path)?;
        Ok(())
    }
}

fn config_dir() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        Some(var("HOME")?.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")))
    }
}

fn render(p: &Preferences) -> String {
    let audio = match &p.audio {
        AudioChoice::Paired => "auto".to_owned(),
        AudioChoice::None => "none".to_owned(),
        AudioChoice::Input(id) => format!("input:{id}"),
    };
    let mut lines = vec![
        format!("device={}", p.device_id),
        format!("name={}", p.device_name),
        format!("audio={audio}"),
        format!("volume={}", p.volume),
        format!("muted={}", p.muted),
    ];
    if let Some(f) = &p.format {
        let (n, d) = f.fps;
        lines.push(format!(
            "format={} {} {n} {d} {}",
            f.width, f.height, f.codec
        ));
    }
    lines.join("\n") + "\n"
}

fn parse(text: &str) -> Option<Preferences> {
    let get = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(k, value)| (k == key).then_some(value))
    };
    Some(Preferences {
        device_id: get("device")?.to_owned(),
        device_name: get("name")?.to_owned(),
        format: get("format").and_then(parse_format),
        audio: match get("audio") {
            Some("none") => AudioChoice::None,
            Some(value) => value
                .strip_prefix("input:")
                .map_or(AudioChoice::Paired, |id| AudioChoice::Input(id.to_owned())),
            None => AudioChoice::Paired,
        },
        volume: get("volume")
            .and_then(|v| v.parse().ok())
            .filter(|v: &f64| v.is_finite())
            .unwrap_or(1.0),
        muted: get("muted") == Some("true"),
    })
}

fn parse_format(value: &str) -> Option<VideoFormat> {
    let mut parts = value.split(' ');
    let mut number = || parts.next()?.parse::<i32>().ok().filter(|n| *n > 0);
    let (width, height) = (number()?, number()?);
    let fps = (number()?, number()?);
    let codec = match parts.next()? {
        "MJPEG" => Codec::Jpeg,
        raw => Codec::Raw(raw.to_owned()),
    };
    Some(VideoFormat {
        width,
        height,
        fps,
        codec,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preferences(codec: Codec, audio: AudioChoice) -> Preferences {
        Preferences {
            device_id: r"\\?\usb#vid_534d&pid_2109=1".into(),
            device_name: "USB Video = HDMI".into(),
            format: Some(VideoFormat {
                width: 1280,
                height: 720,
                fps: (60000, 1001),
                codec,
            }),
            audio,
            volume: 0.35,
            muted: true,
        }
    }

    #[test]
    fn survives_a_round_trip() {
        for p in [
            preferences(Codec::Jpeg, AudioChoice::Paired),
            preferences(Codec::Raw("YUY2".into()), AudioChoice::None),
            preferences(Codec::Jpeg, AudioChoice::Input("{0.0.1}.{a=b}".into())),
        ] {
            assert_eq!(parse(&render(&p)), Some(p));
        }
    }

    #[test]
    fn damaged_values_fall_back_to_defaults() {
        assert_eq!(parse(""), None);
        let p = parse("device=a\nname=b\nformat=1280 720 60 0 MJPEG\nvolume=NaN").unwrap();
        assert_eq!((p.format, p.volume, p.muted), (None, 1.0, false));
    }
}
