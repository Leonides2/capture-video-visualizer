//! Los frames pasan por memoria de CPU. Funciona en todos los sistemas.

use std::sync::Arc;

use anyhow::Result;
use capture_core::{FrameStats, VideoOutput, VideoSink};
use gst::prelude::*;
use gst_video::prelude::*;
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::{FrameSource, Redraw, Slot};

type Frame = (SharedPixelBuffer<Rgba8Pixel>, Option<gst::ClockTime>);

pub struct Source {
    next: Slot<Frame>,
    stats: Arc<FrameStats>,
}

pub struct Output {
    next: Slot<Frame>,
    redraw: Redraw,
}

pub fn create(stats: Arc<FrameStats>, redraw: Redraw) -> (Source, Output) {
    let next = Slot::default();
    (
        Source {
            next: next.clone(),
            stats,
        },
        Output { next, redraw },
    )
}

impl FrameSource for Source {
    fn setup(&mut self, _: &slint::GraphicsAPI<'_>) -> Result<()> {
        Ok(())
    }

    fn next_frame(&mut self) -> Option<slint::Image> {
        let (pixels, pts) = self.next.lock().unwrap().take()?;
        self.stats.frame_presented(pts);
        Some(slint::Image::from_rgba8(pixels))
    }
}

impl VideoOutput for Output {
    fn create_sink(&self, _: &gst::Pipeline) -> Result<VideoSink> {
        let convert = gst::ElementFactory::make("videoconvert")
            .property("n-threads", 0u32)
            .build()?;
        let appsink = gst_app::AppSink::builder()
            .caps(
                &gst_video::VideoCapsBuilder::new()
                    .format(gst_video::VideoFormat::Rgba)
                    .build(),
            )
            .enable_last_sample(false)
            .max_buffers(1)
            .drop(true)
            .build();
        let (next, redraw) = (self.next.clone(), self.redraw.clone());
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Flushing)?;
                    *next.lock().unwrap() = Some(copy(&sample).ok_or(gst::FlowError::Error)?);
                    redraw();
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        let bin = gst::Bin::new();
        bin.add_many([&convert, appsink.upcast_ref()])?;
        convert.link(&appsink)?;
        let input = convert
            .static_pad("sink")
            .expect("videoconvert tiene entrada");
        bin.add_pad(&gst::GhostPad::with_target(&input)?)?;
        Ok(super::sink(bin.upcast(), appsink))
    }

    fn clear(&self) {
        self.next.lock().unwrap().take();
    }
}

fn copy(sample: &gst::Sample) -> Option<Frame> {
    let buffer = sample.buffer()?;
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
    let mut pixels = SharedPixelBuffer::new(frame.width(), frame.height());
    let stride = frame.plane_stride()[0] as usize;
    let row = frame.width() as usize * 4;
    for (src, dst) in frame
        .plane_data(0)
        .ok()?
        .chunks(stride)
        .zip(pixels.make_mut_bytes().chunks_exact_mut(row))
    {
        dst.copy_from_slice(&src[..row]);
    }
    Some((pixels, buffer.pts()))
}
