// ─── main.rs ─────────────────────────────────────────────────────────────────
// Kapellmeister - an AI-first MIDI sequencer and plugin host.
//
// Usage: kapellmeister [OPTIONS]  (see `--help`)
//
// Threads:
//   main         eframe: the window
//   conductor    owns the session; applies every author's transactions
//   audio        the sound card's callback: renders note events and runs
//                the tracks' plugin chains (`engine`)
//   clock        renders note events instead when no audio device plays
//   supervisor   one plugin helper process per track instrument
//   plugin-scan  updates the plugin registry at start
//   midi-out     schedules note events on the ALSA sequencer
//   http         tokio runtime for the HTTP API (off with --no-api)

use kapellmeister::command::Session;
use kapellmeister::engine::registry::{self, Registry};
use kapellmeister::engine::{self, device, supervisor};
use kapellmeister::{agent, api, banner, clock, conductor, console, midi, paths, ui};

/// Default HTTP API port.  Override with `--port <N>`.
const DEFAULT_API_PORT: u16 = 8765;

#[derive(Clone, Copy, Default)]
enum Window {
    Classic,
    #[default]
    Next,
}

struct Args {
    ui: Window,
    no_api: bool,
    port: u16,
    osc_port: Option<u16>,
    /// `None` = loopback.
    api_host: Option<String>,
    log_level: log::LevelFilter,
    no_audio: bool,
    mock: bool,
    mock_script: Option<String>,
    link: bool,
    audio_device: Option<String>,
    frames: Option<u32>,
    parallel_chains: bool,
    ui_test: bool,
}

const USAGE: &str = "\
Kapellmeister - an AI-first MIDI sequencer and plugin host

USAGE: kapellmeister [OPTIONS]
       kapellmeister device-profile <name> <file>
           Have the Producer's model write a profile of a hardware device
           from its MIDI documentation (a text file) into
           ~/.kapellmeister/devices/. One billed job; no window opens.

OPTIONS:
  --no-api            Do not start the HTTP API (default: on)
  --port <N>          HTTP API port (default: 8765)
  --osc               Enable the OSC UDP listener on port 57120
  --osc-port <N>      Enable OSC on a custom UDP port
  --api-host <addr>   Bind address for the HTTP API (default: 127.0.0.1).
                      A non-loopback address requires KAPELLMEISTER_API_TOKEN
                      (environment or .env)
  --log <level>       error, warn, info, debug or trace (default: info)
  --audio-device <id> Output device id or name, e.g. hw:CARD=PCH,DEV=0 for
                      the sound card itself (default: the system's; GET
                      /api/audio/devices lists them)
  --frames <N>        Frames per audio callback, 16 to 2048 (default: 256
                      through a sound server, 128 for a card opened directly)
  --no-audio          No sound and no plugins, MIDI out only
  --parallel-chains   Run the plugin chains side by side on several cores,
                      kept awake while the app runs (more power)
  --mock              The Producer never calls a model provider: a keyword
                      stand-in answers (also used when no API key is set)
  --mock-script <f>   Every agent answers from the JSON file f, and spoken
                      clips are heard as its lines; no provider is called
                      (tests; the format is in src/llm/mock.rs)
  --link              Join Ableton Link for tempo and bar-phase sync
  --ui <classic|next> Choose the window (default: next; classic is the old
                      window until it is removed)
  --ui-test           Serve the window's controls on GET /api/ui/tree (tests)
  -V, --version       Print the version
  -h, --help          Print this help

Audio settings can also live in ~/.kapellmeister/settings.json
(audio_device, frames, audio_cpu, parallel_chains); options override them.";

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        ui: Window::default(),
        no_api: false,
        port: DEFAULT_API_PORT,
        osc_port: None,
        api_host: None,
        log_level: log::LevelFilter::Info,
        no_audio: false,
        link: false,
        audio_device: None,
        frames: None,
        mock: false,
        mock_script: None,
        parallel_chains: false,
        ui_test: false,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| it.next().ok_or(format!("{flag} needs a value"));
        match arg.as_str() {
            "--no-api" => parsed.no_api = true,
            "--osc" => parsed.osc_port = Some(57120),
            "--osc-port" => {
                let port = value("--osc-port")?;
                parsed.osc_port = Some(
                    port.parse()
                        .map_err(|_| format!("invalid OSC port {port}"))?,
                );
            }
            "--port" => {
                let v = value("--port")?;
                parsed.port = v.parse().map_err(|_| format!("bad port {v}"))?;
            }
            "--api-host" => parsed.api_host = Some(value("--api-host")?.clone()),
            "--log" => {
                let v = value("--log")?;
                parsed.log_level = v.parse().map_err(|_| format!("bad log level {v}"))?;
            }
            "--no-audio" => parsed.no_audio = true,
            "--parallel-chains" => parsed.parallel_chains = true,
            "--mock" => parsed.mock = true,
            "--ui" => {
                parsed.ui = match value("--ui")?.as_str() {
                    "classic" => Window::Classic,
                    "next" => Window::Next,
                    other => return Err(format!("unknown --ui {other}; choose classic or next")),
                }
            }
            "--mock-script" => parsed.mock_script = Some(value("--mock-script")?.clone()),
            "--ui-test" => parsed.ui_test = true,
            "--link" if kapellmeister::sync::LinkSync::is_supported() => parsed.link = true,
            "--link" => return Err("--link requires a build with the link feature".into()),
            "--audio-device" => parsed.audio_device = Some(value("--audio-device")?.clone()),
            "--frames" => {
                let v = value("--frames")?;
                let frames: u32 = v.parse().map_err(|_| format!("bad frame count {v}"))?;
                if !device::FRAMES.contains(&frames) {
                    let (min, max) = (device::FRAMES.start(), device::FRAMES.end());
                    return Err(format!("--frames {frames} is outside {min}..={max}"));
                }
                parsed.frames = Some(frames);
            }
            "-V" | "--version" => {
                println!("Kapellmeister {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other} (see --help)")),
        }
    }
    Ok(parsed)
}

/// `kapellmeister device-profile <name> <file>`: one billed job, no window.
fn device_profile(name: &str, file: &str) -> Result<String, String> {
    use kapellmeister::llm::backend::{HttpBackend, session_spent_usd};
    use kapellmeister::{config, midi::device::profile_dir};

    let cfg = config::get();
    let model = config::role_model(cfg, &cfg.roles.producer, &config::selectable_models());
    let mut backend = HttpBackend::for_model(&model, cfg).map_err(|e| e.to_string())?;
    let chart = std::path::Path::new(file);
    let path = agent::device_profile::from_file(&mut backend, name, chart, &profile_dir())?;
    Ok(format!(
        "Wrote {} with {model} (${:.3}).\n\
         It is a draft. Check every message against the device's documentation, then set\n\
         \"reviewed\" to true in the file: until then nothing of it is sent to the device.",
        path.display(),
        session_spent_usd()
    ))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [command, name, file] = args.as_slice()
        && command == "device-profile"
    {
        match device_profile(name, file) {
            Ok(done) => println!("{done}"),
            Err(why) => {
                eprintln!("kapellmeister: {why}");
                std::process::exit(1);
            }
        }
        return;
    }
    let args = match parse_args(&args) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("kapellmeister: {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(args) {
        let msg = format!("Kapellmeister failed to start:\n\n{e}");
        eprintln!("{msg}");
        // Started from a desktop launcher, nobody would see stderr.
        if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
            show_startup_error(&msg);
        }
        std::process::exit(1);
    }
}

/// Show a desktop error dialog when startup fails before the window exists.
fn show_startup_error(msg: &str) {
    let dialogs: [Vec<String>; 3] = [
        vec![
            "zenity".into(),
            "--error".into(),
            "--no-wrap".into(),
            "--title=Kapellmeister".into(),
            format!("--text={msg}"),
        ],
        vec![
            "kdialog".into(),
            "--title".into(),
            "Kapellmeister".into(),
            "--error".into(),
            msg.into(),
        ],
        vec![
            "xmessage".into(),
            "-center".into(),
            "-title".into(),
            "Kapellmeister".into(),
            msg.into(),
        ],
    ];
    for dialog in dialogs {
        let shown = std::process::Command::new(&dialog[0])
            .args(&dialog[1..])
            .status()
            .is_ok_and(|s| s.success());
        if shown {
            return;
        }
    }
}

/// On SIGINT or SIGTERM, writes the autosave and flushes the shadow journal
/// (plugin states included) before exiting with 128 plus the signal; a second
/// signal ends it at once.
fn save_on_quit(
    projects: kapellmeister::projects::Handle,
    journal: kapellmeister::projects::journal::JournalHandle,
    handle: conductor::Handle,
    supervisor: Option<supervisor::Supervisor>,
) {
    use tokio::signal::unix::{SignalKind, signal};
    let spawned = std::thread::Builder::new()
        .name("quit-signal".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(why) => return log::warn!("no autosave on a signal: {why}"),
            };
            rt.block_on(async move {
                let (mut int, mut term) = match (
                    signal(SignalKind::interrupt()),
                    signal(SignalKind::terminate()),
                ) {
                    (Ok(int), Ok(term)) => (int, term),
                    (Err(why), _) | (_, Err(why)) => {
                        return log::warn!("no autosave on a signal: {why}");
                    }
                };
                let code = tokio::select! {
                    _ = int.recv() => 130,
                    _ = term.recv() => 143,
                };
                log::info!("signal received: writing the autosave, then exiting");
                let save = tokio::task::spawn_blocking(move || {
                    if let Err(why) = projects.autosave() {
                        log::warn!("projects: no autosave at signal: {why}");
                    }
                    let states = final_states(&handle, supervisor.as_ref());
                    journal.close(states, std::time::Duration::from_secs(2));
                });
                tokio::select! {
                    _ = save => {}
                    _ = int.recv() => {}
                    _ = term.recv() => {}
                }
                // The window and audio threads are still running. C exit handlers
                // could tear down libraries those threads are using.
                // SAFETY: POSIX _exit takes any status and never returns.
                unsafe { libc::_exit(code) }
            });
        });
    if let Err(why) = spawned {
        log::warn!("no autosave on a signal: {why}");
    }
}

/// The plugin states last known and the revision they are of, for the
/// journal's close (the autosave has just captured them).
fn final_states(
    handle: &conductor::Handle,
    supervisor: Option<&supervisor::Supervisor>,
) -> Option<(u64, Vec<supervisor::Seed>)> {
    let rev = handle.view().session.project.rev;
    let states = supervisor?.last_known_states(rev).ok()?;
    Some((rev, states))
}

fn run(args: Args) -> anyhow::Result<()> {
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        eprintln!("\n!!! PANIC !!!\n{info}\nBacktrace:\n{bt}");
        log::error!("PANIC: {info}");
    }));

    // Network exposure is settled before any thread starts: the API binds
    // loopback unless --api-host says otherwise, and exposing it beyond this
    // machine requires a token.
    let api_host = match args.api_host.as_deref() {
        Some(host) => api::guard::parse_api_host(host).map_err(|e| anyhow::anyhow!(e))?,
        None => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
    };
    // A broken script ends the start before anything runs.
    let stand_in = match (&args.mock_script, args.mock) {
        (Some(file), _) => Some(agent::StandIn::Script(
            kapellmeister::llm::mock::Script::load(file).map_err(|e| anyhow::anyhow!(e))?,
        )),
        (None, true) => Some(agent::StandIn::Keywords),
        (None, false) => None,
    };
    let api_guard = if args.no_api && args.osc_port.is_none() {
        None
    } else {
        let token = kapellmeister::secrets::get(api::guard::TOKEN_VAR);
        Some(api::guard::Guard::for_host(api_host, token).map_err(|e| anyhow::anyhow!(e))?)
    };

    console::init(args.log_level);
    banner::print_banner();
    log::info!("Kapellmeister {}", env!("CARGO_PKG_VERSION"));

    // Plugins: what the last scan found at once, then a scan of what
    // changed since in the background.
    let data_dir = paths::data_dir();
    let helper = paths::km_host();
    let registry = Registry::with(registry::cached(&data_dir));
    // The window and the API rescan through the same, so none overlaps it.
    let rescan = registry::Rescan::default();
    {
        let (registry, helper, data_dir) = (registry.clone(), helper.clone(), data_dir.clone());
        let rescan = rescan.clone();
        let scan = move || registry::refresh(&helper, &data_dir);
        std::thread::Builder::new()
            .name("plugin-scan".into())
            .spawn(move || match rescan.run(&registry, scan) {
                Ok(count) => log::info!("plugins: {count} available"),
                Err(e) => log::warn!("plugins: no scan: {e}"),
            })
            .expect("failed to spawn the plugin scan thread");
    }
    let known: conductor::Known = {
        let registry = registry.clone();
        Box::new(move |key: &str| registry.get(key).is_some())
    };

    let (handle, clock_ports, _conductor) = conductor::spawn(Session::default(), known);
    let journal = kapellmeister::projects::journal::Journal::start(data_dir.join("journal"));
    handle.attach_journal(journal.sender());
    // The session as it last was is back before anything else looks at it:
    // the engine then finds its plugins' states with it.
    let projects = kapellmeister::projects::Handle::start(handle.clone(), data_dir.clone());
    projects.journal(journal.sender());
    let (to_midi, from_clock) = rtrb::RingBuffer::new(4096);
    midi::studio::open(handle.shared(), midi::studio::path());
    midi::io::spawn(from_clock, handle.clone());
    if args.link {
        kapellmeister::sync::spawn(handle.clone())?;
    }
    let mut engine_api = api::EngineApi {
        registry: registry.clone(),
        helper: helper.clone(),
        data_dir: data_dir.clone(),
        rescan,
        projects: Some(projects.clone()),
        ..Default::default()
    };
    let settings = device::load_settings(&data_dir);
    let prepared = if args.no_audio {
        Err("--no-audio".to_string())
    } else {
        let name = args.audio_device.clone().or(settings.audio_device.clone());
        device::prepare(name.as_deref(), args.frames.or(settings.frames))
    };
    // The output lives in `engine_api.audio`, as long as the app does.
    match prepared {
        Err(why) => {
            log::warn!("audio: {why}; running without sound (MIDI out only)");
            clock::spawn(clock_ports, handle.shared().clone(), to_midi);
        }
        Ok(prepared) => {
            let cpu = settings.audio_cpu.or_else(device::default_cpu);
            let wanted = args.parallel_chains || settings.parallel_chains;
            let (chains, awake) = device::parallel_chains(wanted, cpu);
            let sample_rate = prepared.sample_rate();
            let (plans, plan_ports) = engine::plan_rings();
            let (previews, player) = engine::preview::rings();
            let engine = engine::Engine::new(
                f64::from(sample_rate),
                clock_ports,
                handle.shared().clone(),
                plan_ports,
                to_midi,
            )
            .with_parallel_chains(!chains.cores.is_empty())
            .with_previews(player);
            let stats = engine.stats();
            let config = supervisor::Config {
                helper: helper.clone(),
                sample_rate,
                cpu,
                cores: chains.cores.clone(),
            };
            let (supervisor, _) =
                supervisor::spawn(config, handle.clone(), registry.clone(), plans);
            // The autosave is written before a plugin starts.
            let checkpoints = projects.clone();
            supervisor.before_load(std::sync::Arc::new(move |session, states| {
                checkpoints.checkpoint(session, states)
            }));
            match device::start(prepared, engine, cpu) {
                Ok(mut output) => {
                    output.info.chains = chains;
                    output.awake = awake;
                    let (states, changes) = (supervisor.clone(), supervisor.clone());
                    let states_fn: kapellmeister::projects::States =
                        std::sync::Arc::new(move |rev, strict| {
                            if strict {
                                states.project_states(rev)
                            } else {
                                states.project_states_last_known(rev)
                            }
                        });
                    let changes_fn: kapellmeister::projects::Changes =
                        std::sync::Arc::new(move || changes.state_changes());
                    projects.engine(states_fn, changes_fn.clone());
                    // The journal only reads what is known: it must not take
                    // a change from the unsaved-work count.
                    let known = supervisor.clone();
                    journal.engine(
                        std::sync::Arc::new(move |rev, _| known.last_known_states(rev)),
                        changes_fn,
                    );
                    engine_api.supervisor = Some(supervisor);
                    engine_api.stats = Some(stats);
                    engine_api.previews = Some(previews);
                    engine_api.audio = device::Audio::new(output);
                }
                Err((why, engine)) => {
                    log::error!("audio: {why}; running without sound (MIDI out only)");
                    if let Some(engine) = engine {
                        let (clock_ports, to_midi) = engine.into_clock();
                        clock::spawn(clock_ports, handle.shared().clone(), to_midi);
                    }
                }
            }
        }
    }

    let ui_tree = args.ui_test.then(ui::probe::Latest::default);
    engine_api.ui_tree = ui_tree.clone();

    if projects.autosaves() {
        save_on_quit(
            projects.clone(),
            journal.clone(),
            handle.clone(),
            engine_api.supervisor.clone(),
        );
    }

    if let (Some(port), Some(guard)) = (args.osc_port, &api_guard) {
        let addr = kapellmeister::osc::start(api_host, port, guard.clone(), handle.clone())?;
        log::info!("OSC listening on {addr}");
    }
    let api_addr = api_guard.filter(|_| !args.no_api).map(|guard| {
        let port = args.port;
        let handle = handle.clone();
        let engine_api = engine_api.clone();
        std::thread::Builder::new()
            .name("http".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(async move {
                    if let Err(e) = api::run_server(api_host, port, guard, handle, engine_api).await
                    {
                        log::error!("HTTP server error: {e}");
                    }
                });
            })
            .expect("failed to spawn HTTP thread");
        std::net::SocketAddr::new(api_host, port).to_string()
    });

    let agent = agent::spawn(
        handle.clone(),
        registry.clone(),
        engine_api.supervisor.clone(),
        Some(projects.clone()),
        stand_in,
    );

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kapellmeister")
            .with_app_id("kapellmeister")
            .with_icon(std::sync::Arc::new(ui::icon::window_icon()))
            .with_maximized(true)
            .with_inner_size([1920.0, 1080.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    let exit_handle = handle.clone();
    let exit_supervisor = engine_api.supervisor.clone();
    let ran = eframe::run_native(
        "Kapellmeister",
        native_options,
        Box::new(move |cc| {
            let shell: Box<dyn eframe::App> = match args.ui {
                Window::Classic => {
                    Box::new(ui::Shell::new(cc, api_addr, handle, engine_api, agent))
                }
                Window::Next => Box::new(ui::next::Shell::new(
                    cc.egui_ctx.clone(),
                    api_addr,
                    handle,
                    engine_api,
                    agent,
                )),
            };
            // After the window's theme, which sets the styles the probe changes.
            if let Some(latest) = ui_tree {
                ui::probe::install(&cc.egui_ctx, latest);
            }
            Ok(shell)
        }),
    );
    log::info!("window closed");
    // The plugins still run: what they hold now goes into the autosave and shadow journal.
    if let Err(why) = projects.autosave() {
        log::warn!("projects: no autosave at exit: {why}");
    }
    journal.close(
        final_states(&exit_handle, exit_supervisor.as_ref()),
        std::time::Duration::from_secs(2),
    );
    ran.map_err(|e| anyhow::anyhow!("UI error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::{Window, parse_args};

    #[test]
    fn window_choice_defaults_to_next_and_rejects_unknown_shells() {
        let parse = |args: &[&str]| {
            parse_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
                .map(|options| options.ui)
        };
        assert!(matches!(parse(&[]), Ok(Window::Next)));
        assert!(matches!(parse(&["--mock"]), Ok(Window::Next)));
        assert!(matches!(parse(&["--ui", "classic"]), Ok(Window::Classic)));
        assert!(matches!(
            parse(&["--ui", "next", "--mock"]),
            Ok(Window::Next)
        ));
        assert!(parse(&["--ui"]).is_err());
        assert!(parse(&["--ui", "studio"]).is_err());
    }
}
