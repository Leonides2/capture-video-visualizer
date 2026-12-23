#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod settings;
mod video;

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use capture_core::{
    AudioChoice, CaptureBackend, Command, Engine, Event, FormatMenu, FrameStats, State, Status,
    SystemBackend, TestBackend, VideoFormat, rate_label,
};
use slint::{ComponentHandle, ModelRc, RenderingState, SharedString, Timer, VecModel};

use settings::Settings;

slint::include_modules!();

const APP_ID: &str = "com.leoni.capture-video-visualizer";

const HELP: &str = "\
Uso: capture-video-visualizer [opciones]
  --test-source   Señal de prueba en vez de hardware
  --software      Dibuja a través de memoria de CPU (en Windows y macOS es siempre así)
  --no-sync       Arranca mostrando cada frame en cuanto llega
  --size AxB      Arranca con ese tamaño, p. ej. 1280x720
  --bench N       Imprime métricas durante N segundos y sale
  --list          Lista los dispositivos y sale";

thread_local! {
    /// Último estado recibido del motor. Traduce los índices de las listas a dispositivos.
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Options {
    test_source: bool,
    software: bool,
    no_sync: bool,
    list: bool,
    size: Option<(i32, i32)>,
    bench: Option<u64>,
}

impl Options {
    fn parse() -> Result<Option<Self>> {
        let mut options = Self::default();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--test-source" => options.test_source = true,
                "--software" => options.software = true,
                "--no-sync" => options.no_sync = true,
                "--list" => options.list = true,
                "--size" => {
                    let size = args.next().context("--size necesita un tamaño")?;
                    let (width, height) = size.split_once('x').context("Formato: 1280x720")?;
                    options.size = Some((width.parse()?, height.parse()?));
                }
                "--bench" => {
                    options.bench = Some(
                        args.next()
                            .context("--bench necesita los segundos")?
                            .parse()?,
                    )
                }
                "--help" | "-h" => return Ok(None),
                other => anyhow::bail!("Opción desconocida: {other}\n{HELP}"),
            }
        }
        Ok(Some(options))
    }
}

fn main() -> Result<()> {
    let Some(options) = Options::parse()? else {
        println!("{HELP}");
        return Ok(());
    };
    #[cfg(windows)]
    use_bundled_gstreamer();
    gst::init().context("No se pudo iniciar GStreamer")?;
    let backend: Box<dyn CaptureBackend> = if options.test_source {
        Box::new(TestBackend)
    } else {
        Box::new(SystemBackend)
    };
    if options.list {
        return list(backend.as_ref());
    }

    let selector = slint::BackendSelector::new().backend_name("winit".into());
    // GStreamer comparte texturas con Slint a través de EGL.
    let selector = if cfg!(target_os = "linux") {
        selector.require_opengl_es()
    } else {
        selector
    };
    selector.select()?;
    // Wayland busca el icono en el archivo .desktop con este mismo nombre.
    slint::set_xdg_app_id(APP_ID)?;

    // Las pruebas y mediciones no usan ni cambian lo guardado.
    let settings = if options.test_source || options.bench.is_some() {
        None
    } else {
        Settings::open()
    };
    let saved = settings.as_ref().and_then(Settings::saved);
    let settings = Rc::new(RefCell::new(settings));

    let app = App::new()?;
    app.set_message("Buscando dispositivos…".into());
    app.set_show_stats(options.bench.is_some());

    let stats = Arc::new(FrameStats::default());
    let weak = app.as_weak();
    let redraw = Arc::new(move || {
        let _ = weak.upgrade_in_event_loop(|app| app.window().request_redraw());
    });
    let (mut frames, output) = video::create(options.software, stats.clone(), redraw);

    let weak = app.as_weak();
    let print_stats = options.bench.is_some();
    let engine = Rc::new(Engine::spawn(backend, output, stats, move |event| {
        if let (true, Event::Stats(report)) = (print_stats, &event) {
            println!(
                "captura {:5.1} fps | pantalla {:5.1} fps | latencia {:5.1} ms",
                report.captured_fps, report.presented_fps, report.latency_ms
            );
        }
        let _ = weak.upgrade_in_event_loop(move |app| apply(&app, event));
    })?);

    let _ = app.window().set_rendering_notifier({
        let (weak, engine) = (app.as_weak(), engine.clone());
        move |phase, api| match phase {
            RenderingState::RenderingSetup => match frames.setup(api) {
                Ok(()) => engine.send(Command::AutoStart(saved.clone(), options.size)),
                Err(error) => eprintln!("{error:#}"),
            },
            RenderingState::BeforeRendering => {
                if let (Some(frame), Some(app)) = (frames.next_frame(), weak.upgrade()) {
                    app.set_frame(frame);
                }
            }
            _ => {}
        }
    });

    if options.no_sync {
        engine.send(Command::SetSync(false));
    }
    connect(&app, &engine);

    let quit = Timer::default();
    if let Some(seconds) = options.bench {
        quit.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(seconds),
            || {
                let _ = slint::quit_event_loop();
            },
        );
    }
    // Cada segundo como mucho: arrastrar el volumen cambia el estado sin parar.
    let autosave = Timer::default();
    autosave.start(slint::TimerMode::Repeated, Duration::from_secs(1), {
        let settings = settings.clone();
        move || save(&settings)
    });
    app.run()?;
    save(&settings);
    Ok(())
}

fn save(settings: &RefCell<Option<Settings>>) {
    if let (Some(settings), Some(current)) = (
        settings.borrow_mut().as_mut(),
        with_state(State::preferences),
    ) {
        settings.save(current);
    }
}

/// La versión para descargar trae sus propios plugins en una carpeta junto al .exe. Sin ella se
/// usa el GStreamer instalado.
#[cfg(windows)]
fn use_bundled_gstreamer() {
    let Some(plugins) = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("gstreamer-1.0")))
        .filter(|plugins| plugins.is_dir())
    else {
        return;
    };
    let mut variables = vec![
        ("GST_PLUGIN_SYSTEM_PATH_1_0", plugins.into_os_string()),
        // Los de otra versión instalada en el equipo no son compatibles.
        ("GST_PLUGIN_PATH_1_0", "".into()),
        // Sin gst-plugin-scanner, los plugins se examinan en este mismo proceso.
        ("GST_REGISTRY_FORK", "no".into()),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        // Registro propio, para no mezclarlo con el de un GStreamer instalado.
        let folder = std::path::Path::new(&local).join("capture-video-visualizer");
        if std::fs::create_dir_all(&folder).is_ok() {
            variables.push(("GST_REGISTRY_1_0", folder.join("gstreamer.bin").into()));
        }
    }
    for (name, value) in variables {
        // SAFETY: es lo primero que hace el programa; no hay otros hilos.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Las acciones solo envían comandos; la UI cambia cuando el motor publica el nuevo estado.
fn connect(app: &App, engine: &Rc<Engine>) {
    let send = |engine: &Rc<Engine>, command: fn() -> Command| {
        let engine = engine.clone();
        move || engine.send(command())
    };
    app.on_refresh(send(engine, || Command::Refresh));
    app.on_reconnect(send(engine, || Command::Reconnect));
    app.on_stop(send(engine, || Command::Stop));

    app.on_select_device({
        let engine = engine.clone();
        move |index| {
            let id = with_state(|s| s.inventory.video.get(index as usize).map(|d| d.id.clone()));
            if let Some(id) = id {
                engine.send(Command::SelectDevice(id));
            }
        }
    });
    app.on_select_size({
        let engine = engine.clone();
        move |index| {
            select_format(&engine, |formats, menu, current| {
                current.with_size(formats, *menu.sizes.get(index as usize)?)
            });
        }
    });
    app.on_select_rate({
        let engine = engine.clone();
        move |index| {
            select_format(&engine, |formats, menu, current| {
                current.with_rate(formats, *menu.rates.get(index as usize)?)
            });
        }
    });
    app.on_select_codec({
        let engine = engine.clone();
        move |index| {
            select_format(&engine, |_, menu, current| {
                let codec = menu.codecs.get(index as usize)?.clone();
                Some(VideoFormat {
                    codec,
                    ..current.clone()
                })
            });
        }
    });
    app.on_select_audio({
        let engine = engine.clone();
        move |index| {
            let choice = match index {
                0 => Some(AudioChoice::Paired),
                1 => Some(AudioChoice::None),
                n => with_state(|s| s.inventory.audio.get(n as usize - 2).map(|a| a.id.clone()))
                    .map(AudioChoice::Input),
            };
            if let Some(choice) = choice {
                engine.send(Command::SelectAudio(choice));
            }
        }
    });
    app.on_set_volume({
        let engine = engine.clone();
        move |volume| engine.send(Command::SetVolume(f64::from(volume) / 100.0))
    });
    app.on_set_muted({
        let engine = engine.clone();
        move |muted| engine.send(Command::SetMuted(muted))
    });
    app.on_set_sync({
        let engine = engine.clone();
        move |sync| engine.send(Command::SetSync(sync))
    });
}

fn format_menu(state: &State) -> FormatMenu {
    match (state.device(), &state.format) {
        (Some(device), Some(current)) => FormatMenu::new(&device.formats, current),
        _ => FormatMenu::default(),
    }
}

fn select_format(
    engine: &Engine,
    choose: impl FnOnce(&[VideoFormat], &FormatMenu, &VideoFormat) -> Option<VideoFormat>,
) {
    let format = with_state(|state| {
        let current = state.format.as_ref()?;
        let format = choose(&state.device()?.formats, &format_menu(state), current)?;
        // Elegir lo que ya está activo no debe cortar el video.
        (format != *current).then_some(format)
    });
    if let Some(format) = format {
        engine.send(Command::SelectFormat(format));
    }
}

fn with_state<T>(read: impl FnOnce(&State) -> Option<T>) -> Option<T> {
    STATE.with_borrow(|state| state.as_ref().and_then(read))
}

fn apply(app: &App, event: Event) {
    let state = match event {
        Event::Stats(report) => {
            app.set_stats(
                format!(
                    "Captura   {:5.1} fps\nPantalla  {:5.1} fps\nLatencia  {:5.1} ms",
                    report.captured_fps, report.presented_fps, report.latency_ms
                )
                .into(),
            );
            return;
        }
        Event::State(state) => *state,
    };

    let devices = &state.inventory.video;

    // Reemplazar una lista cierra su menú abierto, así que solo se hace si cambió.
    let names = |s: &State| {
        s.inventory
            .video
            .iter()
            .map(|d| d.name.clone())
            .collect::<Vec<_>>()
    };
    let audio_names = |s: &State| {
        ["Automático".to_owned(), "Ninguno".to_owned()]
            .into_iter()
            .chain(s.inventory.audio.iter().map(|a| a.name.clone()))
            .collect::<Vec<_>>()
    };
    let previous = STATE.take();
    if previous.as_ref().map(names) != Some(names(&state)) {
        app.set_devices(model(names(&state)));
    }
    if previous.as_ref().map(audio_names) != Some(audio_names(&state)) {
        app.set_audio_inputs(model(audio_names(&state)));
    }
    let menu = format_menu(&state);
    let previous_menu = previous.as_ref().map(format_menu).unwrap_or_default();
    if previous_menu.sizes != menu.sizes {
        app.set_sizes(model(menu.sizes.iter().map(|(w, h)| format!("{w}x{h}"))));
    }
    if previous_menu.rates != menu.rates {
        app.set_rates(model(menu.rates.iter().map(|&rate| rate_label(rate))));
    }
    if previous_menu.codecs != menu.codecs {
        app.set_codecs(model(menu.codecs.iter().map(ToString::to_string)));
    }

    let index = |position: Option<usize>| position.map_or(-1, |i| i as i32);
    app.set_device_index(index(
        devices
            .iter()
            .position(|d| Some(&d.id) == state.device_id.as_ref()),
    ));
    let format = state.format.as_ref();
    app.set_size_index(index(
        menu.sizes
            .iter()
            .position(|s| format.is_some_and(|f| f.size() == *s)),
    ));
    app.set_rate_index(index(
        menu.rates
            .iter()
            .position(|r| format.is_some_and(|f| f.fps == *r)),
    ));
    app.set_codec_index(index(
        menu.codecs
            .iter()
            .position(|c| format.is_some_and(|f| f.codec == *c)),
    ));
    app.set_audio_index(match &state.audio {
        AudioChoice::Paired => 0,
        AudioChoice::None => 1,
        AudioChoice::Input(id) => state
            .inventory
            .audio
            .iter()
            .position(|a| a.id == *id)
            .map_or(1, |i| i as i32 + 2),
    });
    app.set_active_audio(state.active_audio.clone().unwrap_or_default().into());
    app.set_volume(state.volume as f32 * 100.0);
    app.set_muted(state.muted);
    app.set_sync(state.sync);
    app.set_warning(state.warning.clone().unwrap_or_default().into());
    app.set_has_video(state.status == Status::Playing);
    app.set_message(match &state.status {
        Status::Starting => "Abriendo el dispositivo…".into(),
        Status::Failed(reason) => SharedString::from(reason),
        Status::Disconnected => format!(
            "«{}» no está conectado. Se abrirá en cuanto lo conectes.",
            state.device_name.as_deref().unwrap_or("El dispositivo")
        )
        .into(),
        _ if devices.is_empty() => {
            "No hay dispositivos de video. Conecta uno y se abrirá solo.".into()
        }
        _ => "Selecciona un dispositivo de video".into(),
    });
    STATE.set(Some(state));
}

fn model(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from_iter(
        items.into_iter().map(SharedString::from),
    ))
}

fn list(backend: &dyn CaptureBackend) -> Result<()> {
    let inventory = backend.discover()?;
    for device in &inventory.video {
        let audio = inventory
            .audio
            .iter()
            .find(|a| Some(&a.id) == device.audio_id.as_ref());
        println!("{} [{}]", device.name, device.id);
        println!("  audio: {}", audio.map_or("ninguno", |a| &a.name));
        for format in &device.formats {
            println!("  {format}");
        }
    }
    println!("Entradas de audio:");
    for input in &inventory.audio {
        println!("  {} [{}]", input.name, input.id);
    }
    Ok(())
}
