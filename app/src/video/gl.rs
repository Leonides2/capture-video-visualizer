//! Los frames se quedan en la GPU: GStreamer escribe texturas que Slint dibuja sin copiarlas.
//!
//! Adaptado del ejemplo `gstreamer-player` de Slint
//! (Copyright © SixtyFPS GmbH, licencia MIT).

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use capture_core::{FrameStats, VideoOutput, VideoSink};
use gst::prelude::*;
use gst_gl::prelude::*;

use super::{FrameSource, Redraw, Slot};

type Frame = (gst_video::VideoInfo, gst::Buffer);
type Contexts = Arc<Mutex<Option<(gst_gl::GLContext, gst_gl_egl::GLDisplayEGL)>>>;

pub struct Source {
    next: Slot<Frame>,
    /// La textura en pantalla debe seguir viva hasta que llegue la siguiente.
    current: Option<gst_gl::GLVideoFrame<gst_gl::gl_video_frame::Readable>>,
    context: Option<gst_gl::GLContext>,
    contexts: Contexts,
    stats: Arc<FrameStats>,
}

pub struct Output {
    next: Slot<Frame>,
    contexts: Contexts,
    redraw: Redraw,
}

pub fn create(stats: Arc<FrameStats>, redraw: Redraw) -> (Source, Output) {
    let next = Slot::default();
    let contexts = Contexts::default();
    (
        Source {
            next: next.clone(),
            current: None,
            context: None,
            contexts: contexts.clone(),
            stats,
        },
        Output {
            next,
            contexts,
            redraw,
        },
    )
}

impl FrameSource for Source {
    fn setup(&mut self, api: &slint::GraphicsAPI<'_>) -> Result<()> {
        let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
            bail!("La ventana no usa OpenGL");
        };
        let egl = glutin_egl_sys::egl::Egl::load_with(|symbol| {
            get_proc_address(&std::ffi::CString::new(symbol).unwrap())
        });
        let platform = gst_gl::GLPlatform::EGL;
        // SAFETY: Slint garantiza que su contexto EGL está activo en este hilo durante la llamada,
        // y vive tanto como la ventana.
        let (context, display) = unsafe {
            let display =
                gst_gl_egl::GLDisplayEGL::with_egl_display(egl.GetCurrentDisplay() as usize)?;
            let context = gst_gl::GLContext::new_wrapped(
                &display,
                egl.GetCurrentContext() as usize,
                platform,
                gst_gl::GLContext::current_gl_api(platform).0,
            )
            .context("No se pudo compartir el contexto OpenGL")?;
            (context, display)
        };
        context.activate(true)?;
        context.fill_info()?;
        self.context = Some(context.clone());
        *self.contexts.lock().unwrap() = Some((context, display));
        Ok(())
    }

    fn next_frame(&mut self) -> Option<slint::Image> {
        let (info, buffer) = self.next.lock().unwrap().take()?;
        let pts = buffer.pts();
        if let Some(meta) = buffer.meta::<gst_gl::GLSyncMeta>() {
            meta.wait(self.context.as_ref()?);
        }
        let frame = gst_gl::GLVideoFrame::from_buffer_readable(buffer, &info).ok()?;
        let texture = frame.texture_id(0).ok()?.try_into().ok()?;
        let size = [frame.width(), frame.height()].into();
        self.current = Some(frame);
        self.stats.frame_presented(pts);
        // SAFETY: la textura pertenece a un contexto compartido con el de Slint y `current`
        // la mantiene viva mientras se muestra.
        Some(unsafe {
            slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(texture, size).build()
        })
    }
}

impl VideoOutput for Output {
    fn create_sink(&self, pipeline: &gst::Pipeline) -> Result<VideoSink> {
        let contexts = self.contexts.lock().unwrap();
        let (context, display) = contexts.as_ref().context("La ventana aún no está lista")?;

        let display_context = gst::Context::new(gst_gl::GL_DISPLAY_CONTEXT_TYPE, true);
        display_context.set_gl_display(display);
        pipeline.set_context(&display_context);
        let mut app_context = gst::Context::new("gst.gl.app_context", true);
        app_context
            .get_mut()
            .unwrap()
            .structure_mut()
            .set("context", context);
        pipeline.set_context(&app_context);

        let appsink = gst_app::AppSink::builder()
            .caps(
                &gst_video::VideoCapsBuilder::new()
                    .features([gst_gl::CAPS_FEATURE_MEMORY_GL_MEMORY])
                    .format(gst_video::VideoFormat::Rgba)
                    .field("texture-target", "2D")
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
                    *next.lock().unwrap() = Some(fence(&sample).ok_or(gst::FlowError::Error)?);
                    redraw();
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let element = gst::ElementFactory::make("glsinkbin")
            .property("sink", &appsink)
            .build()?;
        Ok(super::sink(element, appsink))
    }

    fn clear(&self) {
        self.next.lock().unwrap().take();
    }
}

/// Marca el punto en que la GPU termina el frame, para que Slint no lo lea a medias.
fn fence(sample: &gst::Sample) -> Option<Frame> {
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let mut buffer = sample.buffer_owned()?;
    let context = buffer
        .peek_memory(0)
        .downcast_memory_ref::<gst_gl::GLBaseMemory>()?
        .context()
        .clone();
    if let Some(meta) = buffer.meta::<gst_gl::GLSyncMeta>() {
        meta.set_sync_point(&context);
    } else {
        gst_gl::GLSyncMeta::add(buffer.make_mut(), &context).set_sync_point(&context);
    }
    Some((info, buffer))
}
