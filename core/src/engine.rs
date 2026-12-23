use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gst::prelude::*;

use crate::{
    backend::{AudioInput, CaptureBackend, Inventory, VideoDevice, Watch},
    format::{Codec, VideoFormat},
    stats::{FrameStats, StatsReport},
};

const STATS_INTERVAL: Duration = Duration::from_secs(1);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(8);
/// Un aparato aparece como varios nodos seguidos: se espera a que terminen.
const SETTLE: Duration = Duration::from_millis(700);
/// Margen para que aparezca el audio de un aparato recién conectado.
const AUDIO_SETTLE: Duration = Duration::from_secs(2);
/// Una captura que dura menos no se reabre sola: fallaría una y otra vez.
const STABLE: Duration = Duration::from_secs(5);
/// Buffers de audio cortos: con los 200 ms por defecto el audio se oiría tarde.
const AUDIO_BUFFER_US: i64 = 40_000;
const AUDIO_PERIOD_US: i64 = 10_000;

/// Debe superar la latencia del audio; solo se llena si el dibujo se atrasa.
const SYNC_QUEUE: gst::ClockTime = gst::ClockTime::from_mseconds(300);

#[cfg(target_os = "linux")]
const AUDIO_SINK: &str = "pulsesink";
#[cfg(target_os = "windows")]
const AUDIO_SINK: &str = "wasapi2sink";
#[cfg(target_os = "macos")]
const AUDIO_SINK: &str = "osxaudiosink";

/// Destino del video. Lo implementa la UI.
pub trait VideoOutput: Send {
    fn create_sink(&self, pipeline: &gst::Pipeline) -> Result<VideoSink>;
    /// Olvida el último frame al detener la captura.
    fn clear(&self);
}

pub struct VideoSink {
    pub element: gst::Element,
    /// Elemento con la propiedad `sync`.
    pub clocked: gst::Element,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AudioChoice {
    /// El audio del propio aparato; si no tiene, silencio. Nunca el micrófono del sistema.
    #[default]
    Paired,
    None,
    Input(String),
}

#[derive(Debug)]
pub enum Command {
    Refresh,
    /// Abre el dispositivo guardado; si no está conectado, lo espera. Sin ninguno guardado,
    /// abre el primero, con preferencia por los que traen audio.
    /// Con un tamaño, usa el mejor formato que lo tenga.
    AutoStart(Option<Preferences>, Option<(i32, i32)>),
    SelectDevice(String),
    SelectFormat(VideoFormat),
    SelectAudio(AudioChoice),
    SetVolume(f64),
    SetMuted(bool),
    /// `true` alinea video y audio; `false` muestra cada frame en cuanto llega.
    SetSync(bool),
    Reconnect,
    Stop,
}

/// Lo que se recuerda de una ejecución a otra.
#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    pub device_id: String,
    /// Reconoce el aparato si cambia de puerto.
    pub device_name: String,
    pub format: Option<VideoFormat>,
    pub audio: AudioChoice,
    pub volume: f64,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Starting,
    Playing,
    Failed(String),
    /// El dispositivo elegido no está; se abre solo en cuanto aparece.
    Disconnected,
}

/// Todo lo que la UI necesita mostrar. El motor es el único que lo modifica.
#[derive(Clone)]
pub struct State {
    pub inventory: Inventory,
    pub status: Status,
    /// Problema que no impide ver el video.
    pub warning: Option<String>,
    pub device_id: Option<String>,
    /// Se conserva aunque el dispositivo se desconecte.
    pub device_name: Option<String>,
    pub format: Option<VideoFormat>,
    pub audio: AudioChoice,
    /// Entrada que suena en este momento.
    pub active_audio: Option<String>,
    pub volume: f64,
    pub muted: bool,
    pub sync: bool,
}

impl State {
    pub fn device(&self) -> Option<&VideoDevice> {
        let id = self.device_id.as_ref()?;
        self.inventory.video.iter().find(|d| d.id == *id)
    }

    /// `None` si nunca se eligió un dispositivo.
    pub fn preferences(&self) -> Option<Preferences> {
        Some(Preferences {
            device_id: self.device_id.clone()?,
            device_name: self.device_name.clone()?,
            format: self.format.clone(),
            audio: self.audio.clone(),
            volume: self.volume,
            muted: self.muted,
        })
    }

    fn audio_input(&self) -> Option<&AudioInput> {
        let id = match &self.audio {
            AudioChoice::None => return None,
            AudioChoice::Paired => self.device()?.audio_id.as_ref()?,
            AudioChoice::Input(id) => id,
        };
        self.inventory.audio.iter().find(|a| a.id == *id)
    }
}

pub enum Event {
    State(Box<State>),
    Stats(StatsReport),
}

enum Input {
    Command(Command),
    /// Mensajes del pipeline; `u64` es la sesión, para ignorar los de una ya cerrada.
    Bus(u64, gst::Message),
    FirstFrame(u64),
    DevicesChanged,
    Quit,
}

/// Hilo que posee el pipeline. Abrir y cerrar hardware nunca bloquea la UI.
pub struct Engine {
    inputs: Sender<Input>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn spawn(
        backend: Box<dyn CaptureBackend>,
        output: Box<dyn VideoOutput>,
        stats: Arc<FrameStats>,
        on_event: impl Fn(Event) + Send + 'static,
    ) -> Result<Self> {
        let (inputs, receiver) = mpsc::channel();
        let mut worker = Worker {
            backend,
            output,
            stats,
            on_event: Box::new(on_event),
            inputs: inputs.clone(),
            session: None,
            sessions: 0,
            watch: None,
            rescan_at: None,
            size: None,
            lost: false,
            absent: false,
            state: State {
                inventory: Inventory::default(),
                status: Status::Idle,
                warning: None,
                device_id: None,
                device_name: None,
                format: None,
                audio: AudioChoice::Paired,
                active_audio: None,
                volume: 1.0,
                muted: false,
                sync: true,
            },
        };
        let thread = thread::Builder::new()
            .name("capture-engine".into())
            .spawn(move || {
                let mut window = Instant::now();
                loop {
                    let mut wait = STATS_INTERVAL.saturating_sub(window.elapsed());
                    if let Some(at) = worker.rescan_at {
                        wait = wait.min(at.saturating_duration_since(Instant::now()));
                    }
                    match receiver.recv_timeout(wait) {
                        Ok(Input::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                        Ok(input) => worker.handle(input),
                        Err(RecvTimeoutError::Timeout) => {
                            if worker.rescan_at.is_some_and(|at| at <= Instant::now()) {
                                worker.rescan();
                            }
                            if window.elapsed() >= STATS_INTERVAL {
                                worker.tick(window);
                                window = Instant::now();
                            }
                        }
                    }
                }
                worker.close();
            })?;
        Ok(Self {
            inputs,
            thread: Some(thread),
        })
    }

    pub fn send(&self, command: Command) {
        let _ = self.inputs.send(Input::Command(command));
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.inputs.send(Input::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Session {
    id: u64,
    pipeline: gst::Pipeline,
    queue: gst::Element,
    clocked: gst::Element,
    audio: Option<AudioBranch>,
    started: Instant,
}

struct AudioBranch {
    bin: gst::Bin,
    volume: gst::Element,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(bus) = self.pipeline.bus() {
            bus.unset_sync_handler();
        }
    }
}

/// Sincronizado, cada frame espera al audio y la cola debe guardar los que llegan mientras
/// tanto. Sin sincronizar basta uno: si el dibujo se atrasa, se descarta el viejo.
fn size_queue(queue: &gst::Element, sync: bool) {
    let (buffers, time) = if sync {
        (0u32, SYNC_QUEUE)
    } else {
        (1, gst::ClockTime::ZERO)
    };
    queue.set_property("max-size-buffers", buffers);
    queue.set_property("max-size-time", time.nseconds());
}

struct Worker {
    backend: Box<dyn CaptureBackend>,
    output: Box<dyn VideoOutput>,
    stats: Arc<FrameStats>,
    on_event: Box<dyn Fn(Event) + Send>,
    inputs: Sender<Input>,
    session: Option<Session>,
    sessions: u64,
    watch: Option<Watch>,
    /// Cuándo volver a buscar dispositivos tras un aviso.
    rescan_at: Option<Instant>,
    /// Tamaño pedido al arrancar, mientras no se haya abierto nada.
    size: Option<(i32, i32)>,
    /// La captura funcionaba y se cortó sin que el usuario lo pidiera.
    lost: bool,
    /// El dispositivo en uso no apareció en la última búsqueda.
    absent: bool,
    state: State,
}

impl Worker {
    fn handle(&mut self, input: Input) {
        match input {
            Input::Command(command) => self.command(command),
            Input::DevicesChanged => {
                self.rescan_at = Some(Instant::now() + SETTLE);
                return;
            }
            Input::FirstFrame(id) if self.is_current(id) => self.state.status = Status::Playing,
            Input::Bus(id, message) if self.is_current(id) => match message.view() {
                gst::MessageView::Error(error) => self.pipeline_error(error),
                gst::MessageView::Eos(_) => {
                    self.lose("El dispositivo dejó de enviar video".into());
                }
                gst::MessageView::Latency(_) => {
                    if let Some(session) = &self.session {
                        let _ = session.pipeline.recalculate_latency();
                    }
                    return;
                }
                _ => return,
            },
            _ => return,
        }
        self.publish();
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Refresh => self.rescan(),
            Command::AutoStart(saved, size) => {
                // Primero se vigila: lo que se conecte durante la búsqueda no se pierde.
                let inputs = self.inputs.clone();
                self.watch = self.backend.watch(Arc::new(move || {
                    let _ = inputs.send(Input::DevicesChanged);
                }));
                self.refresh();
                self.size = size;
                match saved {
                    Some(saved) => self.restore(saved),
                    None => self.open_first(),
                }
            }
            Command::SelectDevice(id) => self.select_device(id),
            Command::SelectFormat(format) => {
                self.state.format = Some(format);
                self.start();
            }
            Command::SelectAudio(choice) => {
                self.state.audio = choice;
                if self.session.is_some() {
                    self.start();
                }
            }
            Command::SetVolume(volume) => {
                self.state.volume = volume.clamp(0.0, 1.0);
                self.state.muted = self.state.volume == 0.0;
                self.apply_volume();
            }
            Command::SetMuted(muted) => {
                self.state.muted = muted;
                self.apply_volume();
            }
            Command::SetSync(sync) => {
                self.state.sync = sync;
                if let Some(session) = &self.session {
                    size_queue(&session.queue, sync);
                    session.clocked.set_property("sync", sync);
                }
            }
            Command::Reconnect => {
                self.close();
                self.refresh();
                self.start_or_wait();
            }
            Command::Stop => {
                self.close();
                self.lost = false;
                self.state.status = Status::Idle;
                self.state.warning = None;
            }
        }
    }

    fn tick(&mut self, since: Instant) {
        let Some(session) = &self.session else { return };
        if self.state.status == Status::Starting && session.started.elapsed() > FIRST_FRAME_TIMEOUT
        {
            self.fail("El dispositivo se abrió, pero no envía video".into());
            self.publish();
            return;
        }
        let report = self.stats.take(since);
        // No todos los drivers avisan al desconectar; tampoco basta con no aparecer en la lista,
        // porque alguno se oculta mientras está en uso.
        if self.absent && self.state.status == Status::Playing && report.captured_fps == 0.0 {
            self.lose("El dispositivo se desconectó".into());
            self.publish();
            return;
        }
        (self.on_event)(Event::Stats(report));
    }

    fn refresh(&mut self) {
        match self.backend.discover() {
            Ok(mut inventory) => {
                let in_use = self.session.as_ref().and(self.state.device());
                let missing =
                    in_use.filter(|current| inventory.video.iter().all(|d| d.id != current.id));
                self.absent = missing.is_some();
                inventory.video.extend(missing.cloned());
                self.state.inventory = inventory;
            }
            Err(error) => self.state.warning = Some(format!("{error:#}")),
        }
    }

    /// Vuelve a buscar dispositivos y abre el que se estaba esperando.
    fn rescan(&mut self) {
        self.rescan_at = None;
        let known: Vec<String> = self
            .state
            .inventory
            .video
            .iter()
            .map(|d| d.id.clone())
            .collect();
        self.refresh();

        if self.session.is_some() {
            // El audio del aparato puede aparecer después que su video.
            let audio_arrived = self.state.active_audio.is_none()
                && self.state.warning.is_none()
                && self.state.audio_input().is_some();
            if audio_arrived {
                self.start();
            }
        } else if self.state.device_id.is_none() {
            self.open_first();
        } else if self.lost
            || self.state.status == Status::Disconnected
            || (self.state.status != Status::Idle && self.state.device().is_none())
        {
            if self.state.device().is_none() {
                // En otro puerto tiene otro id. Solo cuenta si acaba de aparecer: con dos
                // aparatos iguales, desconectar uno no debe abrir el otro.
                let moved = self.state.inventory.video.iter().find(|d| {
                    Some(&d.name) == self.state.device_name.as_ref() && !known.contains(&d.id)
                });
                if let Some(id) = moved.map(|d| d.id.clone()) {
                    self.state.device_id = Some(id);
                }
            }
            self.start_or_wait();
            if self.session.is_some() && self.state.active_audio.is_none() {
                self.rescan_at = Some(Instant::now() + AUDIO_SETTLE);
            }
        }
        self.publish();
    }

    fn open_first(&mut self) {
        let devices = &self.state.inventory.video;
        let preferred = devices
            .iter()
            .find(|d| d.audio_id.is_some())
            .or(devices.first());
        if let Some(id) = preferred.map(|d| d.id.clone()) {
            self.select_device(id);
        }
    }

    fn restore(&mut self, saved: Preferences) {
        let devices = &self.state.inventory.video;
        let device = devices
            .iter()
            .find(|d| d.id == saved.device_id)
            .or_else(|| devices.iter().find(|d| d.name == saved.device_name));
        self.state.device_id = Some(device.map_or(saved.device_id, |d| d.id.clone()));
        self.state.device_name = Some(saved.device_name);
        self.state.format = saved.format;
        self.state.audio = saved.audio;
        self.state.volume = saved.volume.clamp(0.0, 1.0);
        self.state.muted = saved.muted;
        self.start_or_wait();
    }

    fn select_device(&mut self, id: String) {
        self.state.device_id = Some(id);
        self.state.device_name = self.state.device().map(|d| d.name.clone());
        self.state.format = None;
        self.state.audio = AudioChoice::Paired;
        self.start();
    }

    /// Conserva el formato si el dispositivo lo ofrece; si no, usa el mejor que tenga.
    fn choose_format(&mut self) {
        let size = self.size.take();
        if let Some(device) = self.state.device() {
            let sized = size.and_then(|size| device.formats.iter().find(|f| f.size() == size));
            let current = self.state.format.as_ref();
            let current = current.filter(|current| device.formats.contains(current));
            self.state.format = sized.or(current).or(device.formats.first()).cloned();
        }
    }

    fn start_or_wait(&mut self) {
        if self.state.device_id.is_some() && self.state.device().is_none() {
            self.close();
            self.state.warning = None;
            self.state.status = Status::Disconnected;
        } else {
            self.start();
        }
    }

    fn start(&mut self) {
        // El driver no admite dos lectores: primero se suelta la sesión anterior.
        self.close();
        self.lost = false;
        self.choose_format();
        self.state.warning = None;
        self.state.status = Status::Starting;
        self.publish();
        let audio = self.state.audio_input().cloned();
        self.open(audio);
    }

    fn open(&mut self, audio: Option<AudioInput>) {
        self.close();
        match self.build(audio.as_ref()) {
            Ok(session) => {
                let started = session.pipeline.set_state(gst::State::Playing).is_ok();
                self.session = Some(session);
                self.state.active_audio = audio.map(|a| a.name);
                self.state.status = Status::Starting;
                // Si falla, el motivo concreto llega por el bus.
                if !started {
                    self.report_start_failure();
                }
            }
            Err(error) => self.fail(format!("{error:#}")),
        }
    }

    fn build(&mut self, audio: Option<&AudioInput>) -> Result<Session> {
        let device = self
            .state
            .device()
            .context("El dispositivo ya no está conectado")?;
        let format = self
            .state
            .format
            .clone()
            .context("El dispositivo no ofrece formatos")?;
        let source = (device.source)()?;

        self.sessions += 1;
        let id = self.sessions;
        let pipeline = gst::Pipeline::new();
        // Se conecta antes de crear nada más para no perder errores de arranque.
        let inputs = self.inputs.clone();
        pipeline
            .bus()
            .context("Pipeline sin bus")?
            .set_sync_handler(move |_, message| {
                let _ = inputs.send(Input::Bus(id, message.clone()));
                gst::BusSyncReply::Drop
            });

        let sink = self.output.create_sink(&pipeline)?;
        sink.clocked.set_property("sync", self.state.sync);

        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", format.caps())
            .build()?;
        let queue = gst::ElementFactory::make("queue")
            .property("max-size-bytes", 0u32)
            .property_from_str("leaky", "downstream")
            .build()?;
        size_queue(&queue, self.state.sync);
        let mut chain = vec![source, filter.clone(), queue.clone()];
        if format.codec == Codec::Jpeg {
            chain.push(gst::ElementFactory::make("jpegdec").build()?);
        }
        chain.push(sink.element);
        pipeline.add_many(&chain)?;
        gst::Element::link_many(&chain)?;

        let stats = self.stats.clone();
        let inputs = self.inputs.clone();
        let first = AtomicBool::new(true);
        filter
            .static_pad("src")
            .context("Filtro sin salida")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                stats.frame_captured();
                if first.swap(false, Relaxed) {
                    let _ = inputs.send(Input::FirstFrame(id));
                }
                gst::PadProbeReturn::Ok
            });

        // Video y audio en el mismo pipeline comparten reloj: eso los mantiene sincronizados.
        let audio = match audio {
            Some(input) => Some(self.build_audio(input, &pipeline)?),
            None => None,
        };
        self.stats.attach(&pipeline);
        Ok(Session {
            id,
            pipeline,
            queue,
            clocked: sink.clocked,
            audio,
            started: Instant::now(),
        })
    }

    fn build_audio(&self, input: &AudioInput, pipeline: &gst::Pipeline) -> Result<AudioBranch> {
        let source = (input.source)()?;
        let sink = gst::ElementFactory::make(AUDIO_SINK).build()?;
        for element in [&source, &sink] {
            for (name, value) in [
                ("buffer-time", AUDIO_BUFFER_US),
                ("latency-time", AUDIO_PERIOD_US),
            ] {
                if element
                    .find_property(name)
                    .is_some_and(|p| p.value_type() == i64::static_type())
                {
                    element.set_property(name, value);
                }
            }
        }
        let volume = gst::ElementFactory::make("volume")
            .property("volume", self.state.volume)
            .property("mute", self.state.muted)
            .build()?;
        let chain = [
            source,
            gst::ElementFactory::make("queue").build()?,
            gst::ElementFactory::make("audioconvert").build()?,
            gst::ElementFactory::make("audioresample").build()?,
            volume.clone(),
            sink,
        ];
        let bin = gst::Bin::new();
        bin.add_many(&chain)?;
        gst::Element::link_many(&chain)?;
        pipeline.add(&bin)?;
        Ok(AudioBranch { bin, volume })
    }

    fn apply_volume(&self) {
        if let Some(audio) = self.session.as_ref().and_then(|s| s.audio.as_ref()) {
            audio.volume.set_property("volume", self.state.volume);
            audio.volume.set_property("mute", self.state.muted);
        }
    }

    fn pipeline_error(&mut self, error: &gst::message::Error) {
        eprintln!("GStreamer: {} ({:?})", error.error(), error.debug());
        let from_audio = self
            .session
            .as_ref()
            .and_then(|s| s.audio.as_ref())
            .is_some_and(|audio| {
                error
                    .src()
                    .is_some_and(|src| src.has_as_ancestor(&audio.bin))
            });
        if from_audio {
            self.open(None);
            self.state.warning = Some(format!("Sin audio: {}", error.error()));
        } else {
            self.lose(error.error().to_string());
        }
    }

    /// Fallo del dispositivo. Si estaba funcionando pudo desconectarse: se comprueba, y se
    /// vuelve a abrir cuando regrese.
    fn lose(&mut self, reason: String) {
        self.lost = self.state.status == Status::Playing
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.started.elapsed() > STABLE);
        self.fail(reason);
        if self.watch.is_some() {
            self.rescan_at = Some(Instant::now() + SETTLE);
        }
    }

    /// El error del bus suele estar ya en cola; este es el mensaje por si no llegara.
    fn report_start_failure(&mut self) {
        self.state.warning = Some("El sistema rechazó la apertura del dispositivo".into());
    }

    fn fail(&mut self, reason: String) {
        self.close();
        self.state.status = Status::Failed(reason);
    }

    fn close(&mut self) {
        self.session = None;
        self.absent = false;
        self.state.active_audio = None;
        self.output.clear();
    }

    fn is_current(&self, id: u64) -> bool {
        self.session.as_ref().is_some_and(|s| s.id == id)
    }

    fn publish(&self) {
        (self.on_event)(Event::State(Box::new(self.state.clone())));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc::Receiver};

    use super::*;
    use crate::{backend::OnChange, test_source::TestBackend};

    /// Cuenta como dibujado todo frame que llega al final.
    #[derive(Default)]
    struct NullOutput(Arc<FrameStats>);

    impl VideoOutput for NullOutput {
        fn create_sink(&self, _: &gst::Pipeline) -> Result<VideoSink> {
            let element = gst::ElementFactory::make("fakesink").build()?;
            let stats = self.0.clone();
            // Al salir de la cola, sin esperar a que el sumidero lo libere.
            element.static_pad("sink").unwrap().add_probe(
                gst::PadProbeType::BUFFER,
                move |_, info| {
                    stats.frame_presented(info.buffer().and_then(|b| b.pts()));
                    gst::PadProbeReturn::Ok
                },
            );
            Ok(VideoSink {
                clocked: element.clone(),
                element,
            })
        }
        fn clear(&self) {}
    }

    /// Fuente de audio que no se puede abrir.
    struct BrokenAudio;

    impl CaptureBackend for BrokenAudio {
        fn discover(&self) -> Result<Inventory> {
            let mut inventory = TestBackend.discover()?;
            inventory.audio[0].source = Arc::new(|| {
                Ok(gst::ElementFactory::make("filesrc")
                    .property("location", "/no/existe")
                    .build()?)
            });
            Ok(inventory)
        }
    }

    fn engine(backend: impl CaptureBackend + 'static) -> (Engine, Receiver<Event>) {
        gst::init().unwrap();
        let (tx, rx) = mpsc::channel();
        let stats = Arc::<FrameStats>::default();
        let output = NullOutput(stats.clone());
        let engine = Engine::spawn(Box::new(backend), Box::new(output), stats, move |e| {
            let _ = tx.send(e);
        });
        (engine.unwrap(), rx)
    }

    fn wait_for(events: &Receiver<Event>, matches: impl Fn(&State) -> bool) -> State {
        loop {
            match events
                .recv_timeout(Duration::from_secs(10))
                .expect("el estado esperado no llegó")
            {
                Event::State(state) if matches(&state) => return *state,
                _ => {}
            }
        }
    }

    #[test]
    fn format_change_and_stop_are_reflected_in_state() {
        let (engine, events) = engine(TestBackend);
        engine.send(Command::Refresh);
        engine.send(Command::SelectDevice("test-video".into()));
        engine.send(Command::SelectAudio(AudioChoice::None));
        let state = wait_for(&events, |s| {
            s.status == Status::Playing && s.audio == AudioChoice::None
        });
        let other = state.device().unwrap().formats[2].clone();

        engine.send(Command::SelectFormat(other.clone()));
        wait_for(&events, |s| {
            s.status == Status::Playing && s.format.as_ref() == Some(&other)
        });

        engine.send(Command::Stop);
        wait_for(&events, |s| s.status == Status::Idle);
    }

    /// Señal de prueba que se puede conectar y desconectar.
    #[derive(Clone, Default)]
    struct Pluggable {
        id: Arc<Mutex<Option<&'static str>>>,
        changed: Arc<Mutex<Option<OnChange>>>,
        /// Última fuente abierta.
        source: Arc<Mutex<Option<gst::Element>>>,
    }

    impl Pluggable {
        fn plug(&self, id: Option<&'static str>) {
            *self.id.lock().unwrap() = id;
            if let Some(changed) = &*self.changed.lock().unwrap() {
                changed();
            }
        }

        /// Como al tirar del cable: el driver da error y el dispositivo deja de estar.
        fn pull_out(&self) {
            let source = self.source.lock().unwrap().take().unwrap();
            gst::element_error!(source, gst::ResourceError::NotFound, ["desconectado"]);
            self.plug(None);
        }
    }

    impl CaptureBackend for Pluggable {
        fn discover(&self) -> Result<Inventory> {
            let mut inventory = TestBackend.discover()?;
            match *self.id.lock().unwrap() {
                Some(id) => {
                    let video = &mut inventory.video[0];
                    video.id = id.into();
                    let (create, opened) = (video.source.clone(), self.source.clone());
                    video.source = Arc::new(move || {
                        let source = create()?;
                        *opened.lock().unwrap() = Some(source.clone());
                        Ok(source)
                    });
                }
                None => inventory.video.clear(),
            }
            Ok(inventory)
        }

        fn watch(&self, changed: OnChange) -> Option<Watch> {
            *self.changed.lock().unwrap() = Some(changed);
            Some(Box::new(()))
        }
    }

    fn saved(id: &str) -> Preferences {
        Preferences {
            device_id: id.into(),
            device_name: "Señal de prueba".into(),
            format: Some(TestBackend.discover().unwrap().video[0].formats[2].clone()),
            audio: AudioChoice::None,
            volume: 0.4,
            muted: true,
        }
    }

    #[test]
    fn saved_preferences_are_restored() {
        let (engine, events) = engine(TestBackend);
        let saved = saved("test-video");
        engine.send(Command::AutoStart(Some(saved.clone()), None));
        let state = wait_for(&events, |s| s.status == Status::Playing);
        assert_eq!(state.preferences(), Some(saved));
    }

    #[test]
    fn saved_device_opens_when_connected_even_on_another_port() {
        let backend = Pluggable::default();
        let (engine, events) = engine(backend.clone());
        let saved = saved("puerto-1");
        engine.send(Command::AutoStart(Some(saved.clone()), None));
        let state = wait_for(&events, |s| s.status == Status::Disconnected);
        // Esperar no debe hacer olvidar lo guardado.
        assert_eq!(state.preferences(), Some(saved.clone()));

        backend.plug(Some("puerto-2"));
        let state = wait_for(&events, |s| s.status == Status::Playing);
        assert_eq!(state.device_id.as_deref(), Some("puerto-2"));
        assert_eq!(state.format, saved.format);
    }

    #[test]
    fn first_device_opens_when_connected() {
        let backend = Pluggable::default();
        let (engine, events) = engine(backend.clone());
        engine.send(Command::AutoStart(None, None));
        wait_for(&events, |s| s.inventory.video.is_empty());
        backend.plug(Some("nuevo"));
        wait_for(&events, |s| s.status == Status::Playing);
    }

    #[test]
    fn capture_resumes_after_unplugging() {
        let backend = Pluggable::default();
        backend.plug(Some("a"));
        let (engine, events) = engine(backend.clone());
        engine.send(Command::AutoStart(Some(saved("a")), None));
        let before = wait_for(&events, |s| s.status == Status::Playing);

        backend.pull_out();
        wait_for(&events, |s| s.status == Status::Disconnected);
        backend.plug(Some("a"));
        let after = wait_for(&events, |s| s.status == Status::Playing);
        assert_eq!(after.preferences(), before.preferences());
    }

    #[test]
    fn stopped_capture_is_not_reopened() {
        let backend = Pluggable::default();
        backend.plug(Some("a"));
        let (engine, events) = engine(backend.clone());
        engine.send(Command::AutoStart(None, None));
        wait_for(&events, |s| s.status == Status::Playing);
        engine.send(Command::Stop);
        wait_for(&events, |s| s.status == Status::Idle);
        backend.plug(None);
        wait_for(&events, |s| s.inventory.video.is_empty());
        backend.plug(Some("a"));
        let state = wait_for(&events, |s| !s.inventory.video.is_empty());
        assert_eq!(state.status, Status::Idle);
    }

    /// No aparecer en la lista no basta: algunos drivers ocultan lo que está en uso.
    #[test]
    fn device_missing_from_list_keeps_playing_while_it_sends_video() {
        let backend = Pluggable::default();
        backend.plug(Some("a"));
        let (engine, events) = engine(backend.clone());
        engine.send(Command::AutoStart(None, None));
        wait_for(&events, |s| s.status == Status::Playing);
        backend.plug(None);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Event::State(state)) = events.recv_timeout(Duration::from_millis(100)) {
                assert_eq!(state.status, Status::Playing);
                assert!(state.device().is_some());
            }
        }
    }

    #[test]
    fn missing_device_fails_without_stale_session() {
        let (engine, events) = engine(TestBackend);
        engine.send(Command::SelectDevice("desconectado".into()));
        let state = wait_for(&events, |s| matches!(s.status, Status::Failed(_)));
        assert!(state.active_audio.is_none());
    }

    #[test]
    fn sync_does_not_drop_frames() {
        let (engine, events) = engine(TestBackend);
        engine.send(Command::AutoStart(None, None));
        wait_for(&events, |s| s.status == Status::Playing);
        // El primer segundo incluye el arranque.
        let mut reports = events.iter().filter_map(|e| match e {
            Event::Stats(report) => Some(report),
            Event::State(_) => None,
        });
        let report = reports.nth(1).unwrap();
        assert!(
            report.presented_fps > 0.9 * report.captured_fps,
            "{report:?}"
        );
    }

    #[test]
    fn broken_audio_does_not_stop_video() {
        let (engine, events) = engine(BrokenAudio);
        engine.send(Command::AutoStart(None, None));
        let state = wait_for(&events, |s| {
            s.status == Status::Playing && s.warning.is_some()
        });
        assert!(state.active_audio.is_none());
    }
}
