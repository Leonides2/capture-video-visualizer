use std::sync::Arc;

use anyhow::Result;

use crate::format::VideoFormat;

/// Crea el elemento GStreamer que lee del dispositivo.
pub type SourceFactory = Arc<dyn Fn() -> Result<gst::Element> + Send + Sync>;

#[derive(Clone)]
pub struct VideoDevice {
    /// Estable entre reconexiones en el mismo puerto, a diferencia de `/dev/videoN`.
    pub id: String,
    pub name: String,
    /// Ordenados: el primero es el que se usa por defecto.
    pub formats: Vec<VideoFormat>,
    /// Entrada de audio del mismo aparato, si tiene.
    pub audio_id: Option<String>,
    pub source: SourceFactory,
}

#[derive(Clone)]
pub struct AudioInput {
    pub id: String,
    pub name: String,
    pub source: SourceFactory,
}

#[derive(Clone, Default)]
pub struct Inventory {
    pub video: Vec<VideoDevice>,
    pub audio: Vec<AudioInput>,
}

/// Origen de dispositivos. Permite añadir hardware que necesite otra API sin tocar el motor.
pub trait CaptureBackend: Send {
    fn discover(&self) -> Result<Inventory>;

    /// Llama a `changed` cuando se conecta o desconecta algo, hasta soltar el resultado.
    /// Puede avisar de más: quien lo usa vuelve a llamar a `discover`.
    fn watch(&self, _changed: OnChange) -> Option<Watch> {
        None
    }
}

pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// Mantiene activa la vigilancia de dispositivos.
pub type Watch = Box<dyn Send>;
