//! The app under test: the real binary with its own sound server, folders,
//! port and plugins, driven through its API and its window.

use std::cell::{Cell, RefCell};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub use rustix::process::Signal;
use rustix::process::{Pid, kill_process, kill_process_group};
use serde_json::{Value, json};

use crate::tree::{Node, Tree};
use crate::x11::{self, Display};
use crate::{report, sound};

/// The test instrument: a cosine per note.
pub const SINE: &str = "clap:kapellmeister.test.sine";

const POLL: Duration = Duration::from_millis(25);
/// How long the app may take to show its window and play.
const START_SECS: f64 = 90.0;

pub struct Opts {
    /// Exercise the software clock without an audio device.
    pub no_audio: bool,
    /// Keep a private sequencer source for scenarios where the first CC matters.
    pub midi_input: Option<alsa::seq::Addr>,
    /// Hide all ports except the optional keyboard, including other test windows.
    pub private_midi: bool,
    /// Start a loopback OSC listener on a kernel-assigned port.
    pub osc: bool,
    /// Plugin files or bundles to offer (`.clap`, `.vst3`, `.lv2`).
    pub plugins: Vec<PathBuf>,
    /// Every agent's model (`config.json`'s `roles`); `None` is the stand-in
    /// (`--mock`), and then no API key reaches the app.
    pub model: Option<String>,
    /// The session's spending limit in dollars (`budget_usd`; the app
    /// takes 0 as no limit, so a real model needs more).
    pub budget: f64,
    pub jam_min_section_seconds: Option<u16>,
    /// Without a `model`: what the stand-in answers and hears
    /// (`--mock-script`, the format in `src/llm/mock.rs`) instead of the
    /// keywords of `--mock`.
    pub script: Option<Value>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            midi_input: None,
            private_midi: false,
            no_audio: false,
            osc: false,
            plugins: vec![test_plugin()],
            model: None,
            budget: 0.5,
            jam_min_section_seconds: None,
            script: None,
        }
    }
}

/// The test plugin as a `.clap` file (a link to the library cargo built).
pub fn test_plugin() -> PathBuf {
    let link = report::run_dir().join("km-test-plugin.clap");
    let exe = std::env::current_exe().expect("test executable");
    let library = exe.with_file_name("libkm_test_plugin.so");
    assert!(library.exists(), "{} is missing", library.display());
    match std::os::unix::fs::symlink(library, &link) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => panic!("cannot link the test plugin: {e}"),
    }
    link
}

pub struct App {
    // Only the primary app writes the scenario's report row.
    scenario: Option<String>,
    /// This scenario's folder: logs, screenshots, evidence.
    pub dir: PathBuf,
    /// Sockets need a short path: the sound server's and the runtime folder.
    runtime: PathBuf,
    env: Vec<(&'static str, String)>,
    /// API keys for a real model: handed to the app alone, never to the
    /// sound server or the recorder, and written nowhere.
    keys: Vec<(&'static str, String)>,
    args: Vec<String>,
    pub port: u16,
    pulse: Child,
    silent_playback: Option<Child>,
    child: RefCell<Option<Child>>,
    display: Display,
    window: Cell<Option<u32>>,
    pub(super) http: ureq::Agent,
    last_sound: RefCell<Vec<f32>>,
    started: Instant,
}

/// A key held down until this is dropped.
pub struct Held<'a> {
    app: &'a App,
    keysym: u32,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let before = self.app.frame();
        self.app.display.key(self.keysym, false);
        self.app.display.sync();
        if !std::thread::panicking() {
            self.app.wait_frames(before);
        }
    }
}

/// A plugin's own window: where it is on the screen and how large.
pub struct PluginWindow {
    pub id: u32,
    pub origin: (i32, i32),
    pub size: (u16, u16),
}

fn private_dir(path: &Path) {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", path.display()));
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

/// The ALSA configuration that sends `default` and `pulse` to the private
/// server only.
fn asoundrc(server: &str) -> String {
    let pcm = format!(
        "{{ type pulse server \"{server}\" hint {{ show on description \"Private PulseAudio\" }} }}"
    );
    let ctl = format!("{{ type pulse server \"{server}\" }}");
    format!("pcm.!default {pcm}\nctl.!default {ctl}\npcm.!pulse {pcm}\nctl.!pulse {ctl}\n")
}

impl App {
    /// The app on its own sound server, folders and port, ready to play and
    /// to be clicked. Refuses to run outside `scripts/with-xvfb.sh`.
    pub fn start(opts: Opts) -> App {
        let scenario = report::scenario_name();
        let dir = report::run_dir().join(&scenario);
        Self::start_in(opts, dir, Some(scenario))
    }

    /// A second app in this scenario. Its sibling folder keeps both windows'
    /// screenshots visible to the runner's contact sheet.
    pub fn peer(&self, opts: Opts) -> App {
        let peer = Self::start_in(opts, self.dir.with_extension("peer"), None);
        for (app, lower) in [(self, false), (&peer, true)] {
            let win = app.window();
            app.display.place_in_half(win, lower);
            app.until("both app windows to be visible", 5.0, |a| {
                a.display.fits_half(win, lower).then_some(())
            });
        }
        for app in [self, &peer] {
            app.wait_frames(app.frame());
        }
        peer
    }

    fn start_in(opts: Opts, dir: PathBuf, scenario: Option<String>) -> App {
        assert_eq!(
            std::env::var("KM_XVFB").as_deref(),
            Ok("1"),
            "the acceptance suite sends synthetic input: run it through ./scripts/with-xvfb.sh"
        );
        assert!(
            opts.model.is_none() || opts.budget > 0.0,
            "a real model needs a spending limit above 0"
        );
        let display = Display::open();
        let binary = Path::new(env!("CARGO_BIN_EXE_kapellmeister"));
        assert!(
            binary.with_file_name("km-host").exists(),
            "the plugin helper is missing: run `cargo build -p km-host` first"
        );
        static SERIAL: AtomicUsize = AtomicUsize::new(0);
        let runtime = std::env::temp_dir().join(format!(
            "km-acceptance-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let (home, work, bin, plugins) = (
            dir.join("home"),
            dir.join("work"),
            dir.join("bin"),
            dir.join("plugins"),
        );
        for folder in [&dir, &runtime, &home, &work, &bin] {
            private_dir(folder);
        }
        for format in ["clap", "vst3", "lv2"] {
            private_dir(&plugins.join(format));
        }
        for plugin in &opts.plugins {
            let format = plugin.extension().and_then(|e| e.to_str()).unwrap_or("");
            assert!(
                ["clap", "vst3", "lv2"].contains(&format),
                "{} is not a plugin file or bundle",
                plugin.display()
            );
            let name = plugin.file_name().expect("a file name");
            let target = plugin.canonicalize().expect("the plugin exists");
            std::os::unix::fs::symlink(target, plugins.join(format).join(name))
                .expect("link the plugin");
        }

        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut config: Value = serde_json::from_str(
            &std::fs::read_to_string(repo.join("config.json")).expect("config.json"),
        )
        .expect("config.json is JSON");
        config["budget_usd"] = json!(opts.budget);
        if let Some(seconds) = opts.jam_min_section_seconds {
            config["jam_min_section_seconds"] = json!(seconds);
        }
        if let Some(model) = &opts.model {
            config["roles"] = json!({ "producer": model, "player": model });
        }
        write(&work.join("config.json"), &config.to_string());
        if let Some(script) = &opts.script {
            assert!(opts.model.is_none(), "a script stands in for the model");
            write(&work.join("script.json"), &script.to_string());
        }
        std::fs::copy(repo.join("styles.json"), work.join("styles.json")).expect("styles.json");
        let opened = dir.join("xdg-open.log");
        let opener = bin.join("xdg-open");
        write(
            &opener,
            &format!("#!/bin/sh\necho \"$@\" >> '{}'\n", opened.display()),
        );
        std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755))
            .expect("xdg-open stand-in");
        let server = format!("unix:{}", runtime.join("pulse.sock").display());
        write(&home.join(".asoundrc"), &asoundrc(&server));

        let inherited = |name: &str| std::env::var(name).unwrap_or_default();
        let path = |p: &Path| p.display().to_string();
        let mut env = vec![
            ("PATH", format!("{}:{}", bin.display(), inherited("PATH"))),
            ("DISPLAY", inherited("DISPLAY")),
            ("XAUTHORITY", inherited("XAUTHORITY")),
            ("LANG", "C.UTF-8".into()),
            ("RUST_BACKTRACE", "1".into()),
            ("HOME", path(&home)),
            ("XDG_RUNTIME_DIR", path(&runtime)),
            ("XDG_CONFIG_HOME", path(&home.join(".config"))),
            ("XDG_CACHE_HOME", path(&home.join(".cache"))),
            ("XDG_DATA_HOME", path(&home.join(".local/share"))),
            ("XDG_SESSION_TYPE", "x11".into()),
            ("KAPELLMEISTER_HOME", path(&dir.join("data"))),
            ("PULSE_SERVER", server),
            ("PULSE_RUNTIME_PATH", path(&runtime.join("pulse"))),
            ("PULSE_SINK", "km_out".into()),
            ("PULSE_SOURCE", "km_mic.monitor".into()),
            ("CLAP_PATH", path(&plugins.join("clap"))),
            ("VST3_PATH", path(&plugins.join("vst3"))),
            ("LV2_PATH", path(&plugins.join("lv2"))),
            ("LIBGL_ALWAYS_SOFTWARE", "1".into()),
            ("WINIT_X11_SCALE_FACTOR", "1".into()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", runtime.join("no-bus").display()),
            ),
            ("GTK_USE_PORTAL", "0".into()),
            ("JACK_NO_START_SERVER", "1".into()),
        ];
        if opts.private_midi {
            env.push(("KM_TEST_PRIVATE_MIDI", "1".into()));
        }
        if let Some(input) = opts.midi_input {
            env.push((
                "KM_TEST_MIDI_INPUT",
                format!("{}:{}", input.client, input.port),
            ));
        }
        // 256 frames: at 128 every underrun of ALSA's pulse plugin stalls the
        // callback for about two seconds.
        let mut args = vec![
            "--ui-test",
            "--audio-device",
            "pulse",
            "--frames",
            "256",
            "--port",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a free port")
            .port();
        args.push(port.to_string());
        if opts.no_audio {
            args.push("--no-audio".into());
        }
        if opts.osc {
            args.extend(["--osc-port".into(), "0".into()]);
        }
        let mut keys = Vec::new();
        match (&opts.model, &opts.script) {
            (None, None) => args.push("--mock".into()),
            (None, Some(_)) => args.extend(["--mock-script".into(), "script.json".into()]),
            (Some(_), _) => {
                for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
                    if let Ok(value) = std::env::var(key) {
                        keys.push((key, value));
                    }
                }
                // The app looks for its keys in the working folder's .env
                // too: linked there, never read here.
                let dotenv = repo.join(".env");
                if dotenv.exists() {
                    std::os::unix::fs::symlink(&dotenv, work.join(".env")).expect("link .env");
                }
            }
        }

        // The sinks exist before the socket does.
        let pulse_log = std::fs::File::create(dir.join("pulse.log")).expect("pulse.log");
        let pulse = Command::new("pulseaudio")
            .args([
                "-n",
                "--daemonize=no",
                "--use-pid-file=no",
                "--exit-idle-time=-1",
            ])
            .args([
                "-L",
                "module-null-sink sink_name=km_out rate=48000 channels=2",
            ])
            .args([
                "-L",
                "module-null-sink sink_name=km_mic rate=48000 channels=1",
            ])
            .arg("-L")
            .arg(format!(
                "module-native-protocol-unix socket={} auth-anonymous=true",
                runtime.join("pulse.sock").display()
            ))
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdout(pulse_log.try_clone().expect("pulse.log"))
            .stderr(pulse_log)
            .spawn()
            .expect("pulseaudio runs");
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .into();
        let mut app = App {
            scenario,
            dir,
            runtime,
            env,
            keys,
            args,
            port,
            pulse,
            silent_playback: None,
            child: RefCell::new(None),
            display,
            window: Cell::new(None),
            http,
            last_sound: RefCell::new(Vec::new()),
            started: Instant::now(),
        };
        let pulse_has = |kind: &str| {
            let list = Command::new("pactl")
                .args(["list", "short", kind])
                .env_clear()
                .envs(app.env.iter().map(|(k, v)| (k, v)))
                .output()
                .expect("pactl (pulseaudio-utils) runs");
            (list.status.success() && !list.stdout.is_empty()).then_some(())
        };
        Self::poll("the private sound server", 10.0, || pulse_has("sinks"));
        // Keep km_out on a short clock when the ALSA stream reopens after an
        // underrun. An idle null sink can otherwise sleep for two seconds.
        let playback = app.silent_playback.insert(
            Command::new("pacat")
                .args([
                    "--playback",
                    "--device=km_out",
                    "--latency-msec=5",
                    "--raw",
                    "--format=float32le",
                    "--rate=48000",
                    "--channels=2",
                    "/dev/zero",
                ])
                .env_clear()
                .envs(app.env.iter().map(|(k, v)| (k, v)))
                .spawn()
                .expect("pacat (pulseaudio-utils) runs"),
        );
        Self::poll("silent playback on the private output", 10.0, || {
            if let Some(status) = playback.try_wait().expect("check pacat") {
                panic!("pacat ended before the app started: {status}");
            }
            // This private server has no other sink input until the app starts.
            pulse_has("sink-inputs")
        });
        app.launch();
        app
    }

    /// Starts the binary and waits until it plays and shows its window.
    fn launch(&self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("app.log"))
            .expect("app.log");
        let child = Command::new(env!("CARGO_BIN_EXE_kapellmeister"))
            .args(&self.args)
            .current_dir(self.dir.join("work"))
            .env_clear()
            .envs(self.env.iter().chain(&self.keys).map(|(k, v)| (k, v)))
            .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
            .stdout(log.try_clone().expect("app.log"))
            .stderr(log)
            .process_group(0)
            .spawn()
            .expect("the app starts");
        *self.child.borrow_mut() = Some(child);
        self.window.set(None);

        self.until("the API", START_SECS, |a| {
            (a.get("/api/status").0 == 200).then_some(())
        });
        let (_, engine) = self.get("/api/engine");
        if self.args.iter().any(|arg| arg == "--no-audio") {
            assert!(engine["audio"].is_null());
        } else {
            assert!(
                !engine["audio"].is_null(),
                "the audio device did not open; see {}",
                self.dir.join("app.log").display()
            );
            // The sound server asks for a few blocks when the stream opens and
            // then for none for up to two seconds; the clock stands still in
            // between.  Only a run of blocks says the callback is steady.
            let blocks = |a: &Self| a.get("/api/meters").1["engine"]["blocks"].as_u64();
            let first = self.until("the audio callback", START_SECS, |a| {
                blocks(a).filter(|n| *n > 0)
            });
            self.until("a steady audio callback", START_SECS, |a| {
                (blocks(a)? >= first + 50).then_some(())
            });
        }
        let links: Vec<String> = ["clap", "vst3", "lv2"]
            .iter()
            .flat_map(|f| {
                std::fs::read_dir(self.dir.join("plugins").join(f))
                    .into_iter()
                    .flatten()
            })
            .flatten()
            .map(|e| e.path().display().to_string())
            .collect();
        self.until("the plugins to be scanned", START_SECS, |a| {
            let (_, rows) = a.get("/api/plugins");
            let found = |link: &String| {
                rows.as_array()
                    .is_some_and(|r| r.iter().any(|p| p["path"].as_str() == Some(link)))
            };
            links.iter().all(found).then_some(())
        });
        self.until("the window's first frame", START_SECS, |a| {
            (a.get("/api/ui/tree").0 == 200).then_some(())
        });
        let window = self.window();
        self.until("the window to fit the screen", 10.0, |a| {
            let fits = a.display.fits(window);
            if !fits {
                a.display.maximize(window);
            }
            fits.then_some(())
        });
        self.focus();
        // Drawn at its final size.
        self.wait_frames(self.frame());
    }

    /// The app's process, while it runs.
    fn pid(&self) -> Option<Pid> {
        self.child.borrow().as_ref().map(Pid::from_child)
    }

    /// The exit status, once the app has ended.
    fn exited(&self) -> Option<ExitStatus> {
        let mut slot = self.child.borrow_mut();
        let child = slot.as_mut()?;
        let status = child.try_wait().expect("wait for the app")?;
        // Its plugin helpers go with it. Forget the process group before restart.
        let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
        slot.take();
        Some(status)
    }

    /// Polls `check` until it answers, at most `secs` seconds, and fails
    /// naming `what` (or the app's exit) otherwise.
    pub fn until<T>(&self, what: &str, secs: f64, mut check: impl FnMut(&Self) -> Option<T>) -> T {
        Self::poll(what, secs, || {
            let found = check(self);
            if found.is_none()
                && let Some(status) = self.exited()
            {
                panic!("the app ended ({status}) while waiting for {what}");
            }
            found
        })
    }

    fn poll<T>(what: &str, secs: f64, mut check: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            if let Some(found) = check() {
                return found;
            }
            assert!(Instant::now() < deadline, "waited {secs} s for {what}");
            std::thread::sleep(POLL);
        }
    }

    fn answer(result: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> (u16, Value) {
        match result {
            Ok(mut response) => {
                let status = response.status().as_u16();
                let text = response.body_mut().read_to_string().unwrap_or_default();
                (
                    status,
                    serde_json::from_str(&text).unwrap_or(Value::String(text)),
                )
            }
            Err(e) => (0, Value::String(e.to_string())),
        }
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The status and body of `GET path`; status 0 when nothing answered.
    pub fn get(&self, path: &str) -> (u16, Value) {
        Self::answer(self.http.get(self.url(path)).call())
    }

    /// The status and body of `POST path` with `body`; status 0 when nothing
    /// answered.
    pub fn post(&self, path: &str, body: Value) -> (u16, Value) {
        Self::answer(self.http.post(self.url(path)).send_json(body))
    }

    /// The status and body of `PUT path` with `body`.
    pub fn put(&self, path: &str, body: Value) -> (u16, Value) {
        Self::answer(self.http.put(self.url(path)).send_json(body))
    }

    /// The window's controls as its latest frame drew them.
    pub fn tree(&self) -> Tree {
        let (status, body) = self.get("/api/ui/tree");
        assert_eq!(status, 200, "GET /api/ui/tree: {body}");
        serde_json::from_value(body).expect("a UI tree")
    }

    fn frame(&self) -> u64 {
        self.tree().frame
    }

    /// Waits for two frames after `before`: the second began after the
    /// input sent before it arrived.
    fn wait_frames(&self, before: u64) {
        self.until("the window to draw", 10.0, |a| {
            (a.frame() >= before + 2).then_some(())
        });
    }

    /// The first control named `name` (its label, or its value without one).
    pub fn find(&self, name: &str) -> Node {
        self.until(&format!("a control named {name:?}"), 10.0, |a| {
            a.tree().find(name).cloned()
        })
    }

    /// The bounded control with this stable identifier.
    pub fn by_id(&self, id: &str) -> Node {
        self.until(&format!("a control with id {id:?}"), 10.0, |a| {
            a.tree().by_id(id).filter(|n| n.bounds.is_some()).cloned()
        })
    }

    fn window(&self) -> u32 {
        if let Some(window) = self.window.get() {
            return window;
        }
        let pid = self.pid().expect("the app runs").as_raw_nonzero().get() as u32;
        let window = self.until("the app's window", START_SECS, |a| a.display.window_of(pid));
        self.window.set(Some(window));
        window
    }

    /// Where `node`'s center is on the screen.
    fn screen(&self, node: &Node, scale: f64) -> (i32, i32) {
        let (x, y) = node.center().expect("the control has bounds");
        let (left, top) = self.display.origin(self.window());
        (
            left + (x * scale).round() as i32,
            top + (y * scale).round() as i32,
        )
    }

    /// Raise this app's window before switching input between two running apps.
    pub fn focus(&self) {
        let window = self.window();
        self.until("the window to have the focus", 10.0, |a| {
            a.display.activate(window).then_some(())
        });
    }

    /// A press on one of the app's controls: its window comes to the front
    /// first, so that a plugin's window over it cannot take the press.
    fn press(&self, node: &Node, button: u8, count: u8) {
        self.focus();
        let tree = self.tree();
        let (x, y) = self.screen(node, tree.pixels_per_point);
        self.display.motion(x, y);
        // A redraw while pressed can outlast egui's click interval on a busy display.
        for _ in 0..count {
            self.display.button(button, true);
            self.display.button(button, false);
        }
        self.display.sync();
        // Input can arrive several frames after we read the control's bounds.
        self.wait_frames(self.frame());
    }

    pub fn expand_rail(&self, name: &str) {
        let toggle = self.by_id(&format!("layout.panel.{name}"));
        if toggle.toggled != Some(true) {
            self.click(&toggle);
        }
        self.by_id(&format!("panel.{name}.resize"));
    }

    pub fn mixer(&self) {
        if self.tree().by_id("panel.mixer.resize").is_none() {
            self.key("ctrl+alt+m");
        }
        self.by_id("panel.mixer.resize");
    }

    pub fn hover(&self, node: &Node) {
        let tree = self.tree();
        let (x, y) = self.screen(node, tree.pixels_per_point);
        self.display.motion(x, y);
        self.display.sync();
        self.wait_frames(tree.frame);
    }

    pub fn click(&self, node: &Node) {
        self.press(node, 1, 1);
    }

    pub fn double_click(&self, node: &Node) {
        self.press(node, 1, 2);
    }

    pub fn right_click(&self, node: &Node) {
        self.press(node, 3, 1);
    }

    pub fn scroll_up(&self, node: &Node) {
        self.press(node, 4, 1);
    }

    pub fn scroll_down(&self, node: &Node) {
        self.press(node, 5, 1);
    }

    /// A click with `modifiers` held, such as `"ctrl"` or `"ctrl+shift"`.
    pub fn click_with(&self, node: &Node, modifiers: &str) {
        let _held: Vec<Held> = modifiers.split('+').map(|key| self.hold(key)).collect();
        self.press(node, 1, 1);
    }

    /// Drags from `node`'s center by `dx`, `dy` points, in steps.
    pub fn drag(&self, node: &Node, dx: f64, dy: f64) {
        self.drag_then(node, dx, dy, || {});
    }

    /// Run an interaction while the pointer still holds the dragged control.
    pub fn drag_then(&self, node: &Node, dx: f64, dy: f64, before_release: impl FnOnce()) {
        self.drag_with(node, dx, dy, || {}, before_release);
    }

    /// Keep the same button press through both callbacks and the intervening motion.
    pub fn drag_with(
        &self,
        node: &Node,
        dx: f64,
        dy: f64,
        after_press: impl FnOnce(),
        before_release: impl FnOnce(),
    ) {
        const STEPS: i32 = 5;
        self.focus();
        let tree = self.tree();
        let scale = tree.pixels_per_point;
        let (x, y) = self.screen(node, scale);
        self.display.motion(x, y);
        self.display.button(1, true);
        self.display.sync();
        self.wait_frames(tree.frame);
        after_press();
        for step in 1..=STEPS {
            let before = self.frame();
            let along = f64::from(step) / f64::from(STEPS);
            let to_x = x + (dx * scale * along).round() as i32;
            let to_y = y + (dy * scale * along).round() as i32;
            self.display.motion(to_x, to_y);
            self.display.sync();
            self.wait_frames(before);
        }
        before_release();
        let before = self.frame();
        self.display.button(1, false);
        self.display.sync();
        self.wait_frames(before);
    }

    /// A key or chord such as `"ctrl+z"`, `"Return"` or `"F9"`.
    pub fn key(&self, spec: &str) {
        self.focus();
        let before = self.frame();
        let keys = x11::chord(spec);
        for &key in &keys {
            self.display.key(key, true);
        }
        for &key in keys.iter().rev() {
            self.display.key(key, false);
        }
        self.display.sync();
        self.wait_frames(before);
    }

    /// Types `text` into the focused control.
    pub fn type_text(&self, text: &str) {
        self.focus();
        let before = self.frame();
        for c in text.chars() {
            let key = x11::char_keysym(c);
            self.display.key(key, true);
            self.display.key(key, false);
        }
        self.display.sync();
        self.wait_frames(before);
    }

    /// Holds the key `name` (such as `"F9"`) until the result is dropped.
    pub fn hold(&self, name: &str) -> Held<'_> {
        self.focus();
        let keysym = x11::keysym(name).unwrap_or_else(|| panic!("unknown key {name:?}"));
        let before = self.frame();
        self.display.key(keysym, true);
        self.display.sync();
        self.wait_frames(before);
        Held { app: self, keysym }
    }

    /// Whether a rectangle in UI points fits inside the window's current client area.
    pub fn client_contains(
        &self,
        [left, top, right, bottom]: [f64; 4],
        pixels_per_point: f64,
    ) -> bool {
        let (width, height) = self.display.size(self.window());
        left >= 0.0
            && top >= 0.0
            && right * pixels_per_point <= f64::from(width)
            && bottom * pixels_per_point <= f64::from(height)
    }

    /// Wait for the app's client area to cover the private screen, including its title-bar space.
    pub fn fullscreen(&self) -> (u16, u16) {
        let window = self.window();
        let size = self.display.fullscreen(window);
        self.until("the client to fill the screen", 5.0, |app| {
            (app.display.origin(window) == (0, 0) && app.display.size(window) == size).then_some(())
        });
        self.wait_frames(self.frame());
        size
    }

    pub fn has_microphone_stream(&self) -> bool {
        let pid = self
            .pid()
            .expect("the app's process")
            .as_raw_nonzero()
            .to_string();
        let reply = Command::new("pactl")
            .args(["--format=json", "list", "source-outputs"])
            .env_clear()
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .output()
            .expect("list the private PulseAudio recording streams");
        assert!(
            reply.status.success(),
            "{}",
            String::from_utf8_lossy(&reply.stderr)
        );
        let streams: Vec<Value> = serde_json::from_slice(&reply.stdout).expect("recording streams");
        streams
            .iter()
            .any(|stream| stream["properties"]["application.process.id"] == pid)
    }

    /// Minimize this window during a drag and deliver the release to a different client.
    pub fn release_over_peer_while_minimized(&self, peer: &App) {
        let own = self.window();
        assert!(self.display.primary_down());
        self.until("the Talk window to own the microphone stream", 5.0, |a| {
            a.has_microphone_stream().then_some(())
        });
        self.display.minimize(own);
        self.until("the original window to minimize", 5.0, |a| {
            (!a.display.viewable(own)).then_some(())
        });
        self.until(
            "the microphone stream to close while the window is minimized",
            5.0,
            |a| (!a.display.viewable(own) && !a.has_microphone_stream()).then_some(()),
        );
        peer.focus();
        peer.hover(&peer.by_id("ask.input"));
        assert!(!self.display.viewable(own));
        assert!(self.display.primary_down());
        peer.display.button(1, false);
        peer.display.sync();
        assert!(!self.display.primary_down());
        self.focus();
        self.until("the original window to return", 5.0, |a| {
            a.display.viewable(own).then_some(())
        });
        self.wait_frames(self.frame());
    }

    /// Give the window a `width` by `height` client and wait until it draws at that size.
    pub fn resize(&self, width: u16, height: u16) {
        let window = self.window();
        self.display.resize(window, width.into(), height.into());
        self.until("the window to take its new size", 5.0, |app| {
            (app.display.size(window) == (width, height)).then_some(())
        });
        self.wait_frames(self.frame());
    }

    /// The window as `<name>.png` in the scenario's folder.
    pub fn shot(&self, name: &str) -> PathBuf {
        self.shot_then(name, || {})
    }

    /// Act as soon as X11 has returned the pixels, before encoding the PNG.
    pub fn shot_then(&self, name: &str, action: impl FnOnce()) -> PathBuf {
        // The frame the tree showed last is on the screen once the next one is.
        self.wait_frames(self.frame());
        let path = self.dir.join(format!("{name}.png"));
        self.display.screenshot(self.window(), &path, None, action);
        path
    }

    /// A plugin's own window, titled `<strip>: <plugin>`, once it is shown.
    pub fn plugin_window(&self, title: &str) -> PluginWindow {
        let id = self.until(&format!("the window {title:?}"), 30.0, |a| {
            a.display.window_titled(title)
        });
        PluginWindow {
            id,
            origin: self.display.origin(id),
            size: self.display.size(id),
        }
    }

    /// Waits until the plugin has painted the `width` by `height` pixels at
    /// `x`, `y` of its window: they show more than one colour.
    pub fn until_painted(
        &self,
        win: &PluginWindow,
        (x, y): (i32, i32),
        (width, height): (u16, u16),
    ) {
        let (left, top) = win.origin;
        self.until("the plugin's window to be painted", 30.0, |a| {
            a.display
                .painted(left + x, top + y, width, height)
                .then_some(())
        });
    }

    /// The colour at `x`, `y` of a plugin's window.
    pub fn pixel_of(&self, win: &PluginWindow, (x, y): (i32, i32)) -> [u8; 3] {
        self.display.pixel(win.origin.0 + x, win.origin.1 + y)
    }

    /// Brings a plugin's window to the front after a key for the app.
    pub fn raise(&self, win: &PluginWindow) {
        self.until("the plugin's window to have focus", 10.0, |a| {
            a.display.activate(win.id).then_some(())
        });
        self.display.raise(win.id);
    }

    /// The project can show through a new editor until the plugin draws.
    pub fn show_panel(&self, win: &PluginWindow, panel: x11::Panel) {
        self.raise(win);
        self.until("the plugin's panel and controls to be visible", 30.0, |a| {
            panel
                .iter()
                .all(|&(at, colour)| a.pixel_of(win, at) == colour)
                .then_some(())
        });
        self.until_painted(win, (0, 0), win.size);
    }

    /// Drags in a plugin's window from `from` by `by`, in its pixels, in
    /// steps the display has taken in before the next. The plugin draws no
    /// frames into the tree: wait for the drag's effect afterwards.
    pub fn drag_in(&self, win: &PluginWindow, from: (i32, i32), by: (i32, i32)) {
        const STEPS: i32 = 5;
        self.raise(win);
        let (x, y) = (win.origin.0 + from.0, win.origin.1 + from.1);
        self.display.motion(x, y);
        self.display.sync();
        self.display.button(1, true);
        self.display.sync();
        for step in 1..=STEPS {
            self.display
                .motion(x + by.0 * step / STEPS, y + by.1 * step / STEPS);
            self.display.sync();
        }
        self.display.button(1, false);
        self.display.sync();
    }

    /// A plugin's window, in front and painted, as `<name>.png` in the
    /// scenario's folder.
    pub fn shot_of(&self, win: &PluginWindow, name: &str, panel: Option<x11::Panel>) -> PathBuf {
        if let Some(markers) = panel {
            self.show_panel(win, markers);
        } else {
            self.raise(win);
            self.until_painted(win, (0, 0), win.size);
        }
        let path = self.dir.join(format!("{name}.png"));
        self.display.screenshot(win.id, &path, panel, || {});
        path
    }

    /// `secs` seconds of the app's output from now, mono at [`sound::RATE`].
    pub fn record_sink(&self, secs: f64) -> Vec<f32> {
        let samples = sound::record(&self.env, secs);
        self.last_sound.replace(samples.clone());
        samples
    }

    /// The app's output from now on, until [`App::stop_recording`].
    pub fn start_recording(&self) -> sound::Recorder {
        sound::Recorder::start(&self.env)
    }

    /// What `recorder` heard, mono at [`sound::RATE`]; kept as evidence.
    pub fn stop_recording(&self, recorder: sound::Recorder) -> Vec<f32> {
        let samples = recorder.finish();
        self.last_sound.replace(samples.clone());
        samples
    }

    /// Plays mono `samples` at [`sound::RATE`] into the app's microphone
    /// and returns once they have played.
    pub fn speak(&self, samples: &[f32]) {
        sound::play(&self.env, samples);
    }

    /// The Producer panel's line: the model of its last turn and what the
    /// session spent (`gpt-6.1-terra, $0.012 of $0.50`).
    pub fn spend_line(&self) -> Option<String> {
        let (status, tree) = self.get("/api/ui/tree");
        let tree: Tree = serde_json::from_value(tree)
            .ok()
            .filter(|_| status == 200)?;
        tree.nodes
            .iter()
            .filter_map(Node::name)
            .find(|name| report::spent_usd(name).is_some())
            .map(String::from)
    }

    /// Sends `signal` to the app and waits for it to end.
    pub fn stop(&self, signal: Signal) -> ExitStatus {
        let pid = self.pid().expect("the app runs");
        kill_process(pid, signal).expect("signal the app");
        Self::poll("the app to end", 30.0, || self.exited())
    }

    /// Ends the app if it still runs, and starts it again on the same
    /// folders, sound server and port.
    pub fn restart(&self) {
        self.kill();
        self.launch();
    }

    fn kill(&self) {
        let Some(mut child) = self.child.borrow_mut().take() else {
            return;
        };
        let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
        let _ = child.wait();
    }

    /// What a failed scenario leaves for a look: the window's controls, the
    /// project and the last recording.
    fn save_evidence(&self) {
        let (_, tree) = self.get("/api/ui/tree");
        let _ = std::fs::write(self.dir.join("tree.json"), tree.to_string());
        let (_, project) = self.get("/api/project");
        let _ = std::fs::write(self.dir.join("project.json"), project.to_string());
        let sound = self.last_sound.borrow();
        if !sound.is_empty() {
            let frames: Vec<[f32; 2]> = sound.iter().map(|&s| [s, s]).collect();
            let _ = kapellmeister::engine::bounce::write_wav(
                &self.dir.join("sink.wav"),
                sound::RATE,
                &frames,
            );
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let passed = !std::thread::panicking();
        if !passed {
            self.save_evidence();
        }
        let running = (self.child.borrow_mut().as_mut())
            .is_some_and(|app| matches!(app.try_wait(), Ok(None)));
        let spent = running
            .then(|| self.spend_line())
            .flatten()
            .and_then(|line| report::spent_usd(&line));
        self.kill();
        if let Some(playback) = &mut self.silent_playback {
            let _ = playback.kill();
            let _ = playback.wait();
        }
        let _ = self.pulse.kill();
        let _ = self.pulse.wait();
        let _ = std::fs::remove_dir_all(&self.runtime);
        let seconds = self.started.elapsed().as_secs_f64();
        if let Some(scenario) = &self.scenario {
            report::append(scenario, passed, seconds, spent);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn alsa_reaches_only_the_private_server() {
        let rc = super::asoundrc("unix:/tmp/x/pulse.sock");
        for name in ["pcm.!default", "ctl.!default", "pcm.!pulse", "ctl.!pulse"] {
            assert!(
                rc.contains(&format!(
                    "{name} {{ type pulse server \"unix:/tmp/x/pulse.sock\""
                )),
                "{rc}"
            );
        }
    }
}
