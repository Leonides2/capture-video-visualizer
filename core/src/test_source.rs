use std::sync::Arc;

use anyhow::Result;

use crate::{
    backend::{AudioInput, CaptureBackend, Inventory, VideoDevice},
    format::{Codec, VideoFormat},
};

/// Barras de color y un pitido por segundo, para probar sin hardware.
pub struct TestBackend;

impl CaptureBackend for TestBackend {
    fn discover(&self) -> Result<Inventory> {
        let formats = [
            (1920, 1080, 60),
            (1920, 1080, 30),
            (1280, 720, 60),
            (1280, 720, 50),
            (1280, 720, 30),
        ]
        .map(|(width, height, fps)| VideoFormat {
            width,
            height,
            fps: (fps, 1),
            codec: Codec::Raw("YUY2".into()),
        })
        .to_vec();

        Ok(Inventory {
            video: vec![VideoDevice {
                id: "test-video".into(),
                name: "Señal de prueba".into(),
                formats,
                audio_id: Some("test-audio".into()),
                source: Arc::new(|| {
                    Ok(gst::ElementFactory::make("videotestsrc")
                        .property("is-live", true)
                        .property_from_str("pattern", "smpte")
                        .build()?)
                }),
            }],
            audio: vec![AudioInput {
                id: "test-audio".into(),
                name: "Pitido de prueba".into(),
                source: Arc::new(|| {
                    Ok(gst::ElementFactory::make("audiotestsrc")
                        .property("is-live", true)
                        .property_from_str("wave", "ticks")
                        .build()?)
                }),
            }],
        })
    }
}
