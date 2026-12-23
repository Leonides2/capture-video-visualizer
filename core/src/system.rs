use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use gst::prelude::*;

use crate::{
    backend::{AudioInput, CaptureBackend, Inventory, OnChange, SourceFactory, VideoDevice, Watch},
    format::VideoFormat,
};

// Se consulta el proveedor de cada sistema en vez de `DeviceMonitor`, que en Linux
// elegiría PipeWire para el video y añadiría una capa entre la capturadora y la app.
#[cfg(target_os = "linux")]
const PROVIDERS: (&str, &str) = ("v4l2deviceprovider", "pulsedeviceprovider");
#[cfg(target_os = "windows")]
const PROVIDERS: (&str, &str) = ("mfdeviceprovider", "wasapi2deviceprovider");
#[cfg(target_os = "macos")]
const PROVIDERS: (&str, &str) = ("avfdeviceprovider", "osxaudiodeviceprovider");

/// Dispositivos reales, a través de la API nativa de cada sistema.
pub struct SystemBackend;

impl CaptureBackend for SystemBackend {
    fn discover(&self) -> Result<Inventory> {
        let audio_devices: Vec<(AudioInput, Option<PathBuf>)> =
            devices(PROVIDERS.1, "Audio/Source")?
                .into_iter()
                .map(|device| {
                    let input = AudioInput {
                        id: property(
                            &device,
                            &["node.name", "device.id", "device.strid", "unique-id"],
                        )
                        .unwrap_or_else(|| device.name().to_string()),
                        name: device.display_name().to_string(),
                        source: source_factory(&device),
                    };
                    (input, audio_hardware(&device))
                })
                .collect();

        let video = devices(PROVIDERS.0, "Video/Source")?
            .into_iter()
            .filter_map(|device| {
                let formats = VideoFormat::from_caps(device.caps()?.as_ref());
                // Los nodos de metadatos y los formatos no soportados quedan fuera.
                if formats.is_empty() {
                    return None;
                }
                let name = device.display_name().to_string();
                let hardware = video_hardware(&device);
                let audio_id = audio_devices
                    .iter()
                    .find(|(input, path)| match (&hardware, path) {
                        (Some((video, _)), Some(audio)) => audio.starts_with(video),
                        (Some(_), None) => false,
                        _ => same_name(&name, &input.name),
                    })
                    .map(|(input, _)| input.id.clone());
                Some(VideoDevice {
                    id: match &hardware {
                        Some((path, index)) => format!("{}#{index}", path.display()),
                        None => property(&device, &["device.path", "device.strid", "unique-id"])
                            .unwrap_or_else(|| name.clone()),
                    },
                    name,
                    formats,
                    audio_id,
                    source: source_factory(&device),
                })
            })
            .collect();

        Ok(Inventory {
            video,
            audio: audio_devices.into_iter().map(|(input, _)| input).collect(),
        })
    }

    fn watch(&self, changed: OnChange) -> Option<Watch> {
        // Cada proveedor va por separado: si uno no sabe vigilar, el otro sigue sirviendo.
        let watched: Vec<_> = [PROVIDERS.0, PROVIDERS.1]
            .into_iter()
            .filter_map(|name| Watched::start(name, changed.clone()))
            .collect();
        (!watched.is_empty()).then(|| Box::new(watched) as Watch)
    }
}

/// Proveedor que avisa de los cambios.
struct Watched(gst::DeviceProvider);

impl Watched {
    fn start(name: &str, changed: OnChange) -> Option<Self> {
        let factory = gst::DeviceProviderFactory::find(name)?
            .load()
            .ok()?
            .downcast::<gst::DeviceProviderFactory>()
            .ok()?;
        // Instancia propia: la compartida, una vez iniciada, respondería a `discover` con su
        // lista guardada, y «Actualizar» dejaría de consultar el hardware.
        let provider = gst::glib::Object::with_type(factory.device_provider_type())
            .downcast::<gst::DeviceProvider>()
            .ok()?;
        provider.bus().set_sync_handler(move |_, message| {
            use gst::MessageView::{DeviceAdded, DeviceRemoved};
            if let DeviceAdded(_) | DeviceRemoved(_) = message.view() {
                changed();
            }
            gst::BusSyncReply::Drop
        });
        provider.start().ok()?;
        Some(Self(provider))
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.0.stop();
        self.0.bus().unset_sync_handler();
    }
}

fn devices(provider: &str, class: &str) -> Result<Vec<gst::Device>> {
    let provider = gst::DeviceProviderFactory::by_name(provider)
        .with_context(|| format!("Falta el plugin de GStreamer que contiene «{provider}»"))?;
    Ok(provider
        .devices()
        .into_iter()
        .filter(|d| d.has_classes(class) && !is_monitor(d))
        .collect())
}

/// PulseAudio/PipeWire también listan «lo que suena por los altavoces» como entrada.
fn is_monitor(device: &gst::Device) -> bool {
    property(device, &["device.class"]).is_some_and(|class| class == "monitor")
}

fn property(device: &gst::Device, names: &[&str]) -> Option<String> {
    let properties = device.properties()?;
    names
        .iter()
        .find_map(|name| properties.get::<String>(*name).ok())
}

fn source_factory(device: &gst::Device) -> SourceFactory {
    let device = device.clone();
    Arc::new(move || {
        device
            .create_element(None)
            .context("No se pudo abrir el dispositivo")
    })
}

/// Ruta en sysfs del aparato USB/PCI al que pertenece el nodo, y número de nodo dentro de él.
fn video_hardware(device: &gst::Device) -> Option<(PathBuf, String)> {
    let node = property(device, &["device.path"])?;
    let sysfs = Path::new("/sys/class/video4linux").join(Path::new(&node).file_name()?);
    let interface = sysfs.join("device").canonicalize().ok()?;
    let index = std::fs::read_to_string(sysfs.join("index")).ok()?;
    // En USB, el nodo cuelga de una interfaz (1-2:1.0) y el aparato es su padre (1-2).
    let is_interface = interface.join("bInterfaceNumber").exists();
    let hardware = if is_interface {
        interface.parent()?.to_path_buf()
    } else {
        interface
    };
    Some((hardware, index.trim().to_owned()))
}

fn audio_hardware(device: &gst::Device) -> Option<PathBuf> {
    let path = property(device, &["sysfs.path", "api.alsa.path.sysfs"])?;
    Some(Path::new("/sys").join(path.trim_start_matches('/')))
}

/// "USB Video (1234:abcd)" y "Digital Audio (USB Video)" son el mismo aparato.
fn same_name(video: &str, audio: &str) -> bool {
    let base = video
        .split('(')
        .next()
        .unwrap_or(video)
        .trim()
        .to_lowercase();
    !base.is_empty() && audio.to_lowercase().contains(&base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_audio_by_name() {
        assert!(same_name(
            "USB Video (534d:2109)",
            "Digital Audio (USB Video)"
        ));
        assert!(!same_name("USB Video", "Logi USB Headset"));
        assert!(!same_name("", "Logi USB Headset"));
    }
}
