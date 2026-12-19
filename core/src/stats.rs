use std::{
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

use gst::prelude::*;

/// Contadores compartidos entre el hilo de captura y el de dibujo.
#[derive(Default)]
pub struct FrameStats {
    captured: AtomicU64,
    presented: AtomicU64,
    age_us: AtomicU64,
    pipeline: Mutex<Option<gst::glib::WeakRef<gst::Pipeline>>>,
}

#[derive(Clone, Debug, Default)]
pub struct StatsReport {
    pub captured_fps: f64,
    pub presented_fps: f64,
    /// Desde que el driver entrega el frame hasta que la UI lo dibuja.
    pub latency_ms: f64,
}

impl FrameStats {
    pub(crate) fn attach(&self, pipeline: &gst::Pipeline) {
        *self.pipeline.lock().unwrap() = Some(pipeline.downgrade());
    }

    pub(crate) fn frame_captured(&self) {
        self.captured.fetch_add(1, Relaxed);
    }

    /// Lo llama la UI al dibujar un frame nuevo.
    pub fn frame_presented(&self, pts: Option<gst::ClockTime>) {
        self.presented.fetch_add(1, Relaxed);
        let pipeline = self
            .pipeline
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|p| p.upgrade());
        let now = pipeline.and_then(|p| p.current_running_time());
        if let (Some(now), Some(pts)) = (now, pts) {
            self.age_us
                .fetch_add(now.saturating_sub(pts).useconds(), Relaxed);
        }
    }

    pub(crate) fn take(&self, since: Instant) -> StatsReport {
        let seconds = since.elapsed().as_secs_f64();
        let presented = self.presented.swap(0, Relaxed) as f64;
        StatsReport {
            captured_fps: self.captured.swap(0, Relaxed) as f64 / seconds,
            presented_fps: presented / seconds,
            latency_ms: self.age_us.swap(0, Relaxed) as f64 / 1000.0 / presented.max(1.0),
        }
    }
}
