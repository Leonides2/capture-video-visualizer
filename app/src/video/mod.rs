//! Lleva los frames de GStreamer a la ventana de Slint.

#[cfg(target_os = "linux")]
mod gl;
mod software;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use capture_core::{FrameStats, VideoOutput, VideoSink};

/// Frame pendiente de dibujar. Solo se guarda el último.
type Slot<T> = Arc<Mutex<Option<T>>>;
type Redraw = Arc<dyn Fn() + Send + Sync>;

/// Lado de la UI: se usa desde el hilo de dibujo.
pub trait FrameSource {
    /// Se llama una vez, con el contexto gráfico de la ventana activo.
    fn setup(&mut self, api: &slint::GraphicsAPI<'_>) -> Result<()>;
    /// `None` si no hay un frame nuevo.
    fn next_frame(&mut self) -> Option<slint::Image>;
}

pub fn create(
    software: bool,
    stats: Arc<FrameStats>,
    redraw: Redraw,
) -> (Box<dyn FrameSource>, Box<dyn VideoOutput>) {
    #[cfg(target_os = "linux")]
    if !software {
        let (source, output) = gl::create(stats, redraw);
        return (Box::new(source), Box::new(output));
    }
    let _ = software;
    let (source, output) = software::create(stats, redraw);
    (Box::new(source), Box::new(output))
}

fn sink(element: gst::Element, appsink: gst_app::AppSink) -> VideoSink {
    use gst::glib::object::Cast;
    VideoSink {
        element,
        clocked: appsink.upcast(),
    }
}
