// ─── main.rs ─────────────────────────────────────────────────────────────────
// Kapellmeister - an AI-first MIDI sequencer and plugin host.
//
// Usage: kapellmeister [OPTIONS]  (see `--help`)
//
// Threads:
//   main       eframe: the window
//   conductor  owns the session; applies every author's transactions
//   clock      renders note events ahead of real time
//   midi-out   schedules them on the ALSA sequencer
//   http       tokio runtime for the HTTP API (off with --no-api)

use kapellmeister::command::Session;
use kapellmeister::{api, banner, clock, conductor, console, midi, ui};

/// Default HTTP API port.  Override with `--port <N>`.
const DEFAULT_API_PORT: u16 = 8765;

struct Args {
    no_api: bool,
    port: u16,
    /// `None` = loopback.
    api_host: Option<String>,
    log_level: log::LevelFilter,
}

const USAGE: &str = "\
Kapellmeister - an AI-first MIDI sequencer and plugin host

USAGE: kapellmeister [OPTIONS]

OPTIONS:
  --no-api            Do not start the HTTP API (default: on)
  --port <N>          HTTP API port (default: 8765)
  --api-host <addr>   Bind address for the HTTP API (default: 127.0.0.1).
                      A non-loopback address requires KAPELLMEISTER_API_TOKEN
                      (environment or .env)
  --log <level>       error, warn, info, debug or trace (default: info)
  -h, --help          Print this help";

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        no_api: false,
        port: DEFAULT_API_PORT,
        api_host: None,
        log_level: log::LevelFilter::Info,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| it.next().ok_or(format!("{flag} needs a value"));
        match arg.as_str() {
            "--no-api" => parsed.no_api = true,
            "--port" => {
                let v = value("--port")?;
                parsed.port = v.parse().map_err(|_| format!("bad port {v}"))?;
            }
            "--api-host" => parsed.api_host = Some(value("--api-host")?.clone()),
            "--log" => {
                let v = value("--log")?;
                parsed.log_level = v.parse().map_err(|_| format!("bad log level {v}"))?;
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
    let api_guard = if args.no_api {
        None
    } else {
        let token = kapellmeister::secrets::get(api::guard::TOKEN_VAR);
        Some(api::guard::Guard::for_host(api_host, token).map_err(|e| anyhow::anyhow!(e))?)
    };

    console::init(args.log_level);
    banner::print_banner();
    log::info!("Kapellmeister {}", env!("CARGO_PKG_VERSION"));

    let (handle, clock_ports, _conductor) = conductor::spawn(Session::default());
    let (to_midi, from_clock) = rtrb::RingBuffer::new(4096);
    clock::spawn(clock_ports, handle.shared().clone(), to_midi);
    midi::io::spawn(from_clock, handle.clone());

    let api_addr = api_guard.map(|guard| {
        let port = args.port;
        let handle = handle.clone();
        std::thread::Builder::new()
            .name("http".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(async move {
                    if let Err(e) = api::run_server(api_host, port, guard, handle).await {
                        log::error!("HTTP server error: {e}");
                    }
                });
            })
            .expect("failed to spawn HTTP thread");
        std::net::SocketAddr::new(api_host, port).to_string()
    });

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
    eframe::run_native(
        "Kapellmeister",
        native_options,
        Box::new(move |cc| Ok(Box::new(ui::Shell::new(cc, api_addr, handle)))),
    )
    .map_err(|e| anyhow::anyhow!("UI error: {e}"))?;
    log::info!("window closed");
    Ok(())
}
