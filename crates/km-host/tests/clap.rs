//! The CLAP backend against Surge XT in real helper processes.  The tests
//! every format shares, on the in-repository test plugin, are in
//! `formats.rs`.  These need Surge XT in `~/.clap` and a display, so they
//! are ignored by default:
//! `cargo test -p km-host --test clap -- --ignored --test-threads=1`.

use std::f64::consts::TAU;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use km_ipc::client::HelperClient;
use km_ipc::handover::{finish_cycle, start_cycle, write_events, write_transport};
use km_ipc::shm::{
    Chain, EV_CC, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND, Event, Transport,
};
use km_ipc::wire::{Format, ParamInfo, PluginDesc, Reply, Request};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, Window};

const RATE: u32 = 48_000;

fn surge() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME is set");
    Path::new(&home).join(".clap/Surge XT.clap")
}

fn load(plugin: &Path) -> (HelperClient, PluginDesc) {
    let mut helper =
        HelperClient::spawn(Path::new(env!("CARGO_BIN_EXE_km-host"))).expect("helper starts");
    let request = Request::Load {
        format: Format::Clap,
        path: plugin.into(),
        plugin_id: String::new(),
    };
    match helper.request(request, &[]).expect("plugin loads").0 {
        Reply::Loaded(desc) => (helper, desc),
        other => panic!("unexpected reply to Load: {other:?}"),
    }
}

fn params(helper: &mut HelperClient) -> Vec<ParamInfo> {
    match helper.request(Request::GetParams, &[]).unwrap().0 {
        Reply::Params { params } => params,
        other => panic!("unexpected reply to GetParams: {other:?}"),
    }
}

fn state(helper: &mut HelperClient) -> Vec<u8> {
    helper.request(Request::GetState, &[]).unwrap().1
}

fn open_editor(helper: &mut HelperClient, title: &str) -> (u32, u32) {
    let title = title.into();
    match helper.request(
        Request::OpenEditor {
            title,
            restored: false,
        },
        &[],
    ) {
        Ok((Reply::EditorOpened { width, height }, _)) => (width, height),
        other => panic!("unexpected reply to OpenEditor: {other:?}"),
    }
}

fn ping(helper: &mut HelperClient) {
    assert_eq!(helper.request(Request::Ping, &[]).unwrap().0, Reply::Pong);
}

fn event(offset: u32, kind: u16, key_or_id: u32, value: f64) -> Event {
    Event {
        offset,
        kind,
        key: key_or_id as u8,
        id: key_or_id,
        value,
        ..Event::default()
    }
}

/// A helper whose plugin is the only stage of a chain.
struct Session {
    helper: HelperClient,
    chain: Chain,
    _chain_fd: OwnedFd,
    frames: usize,
    cycle: u32,
}

impl Session {
    fn start(plugin: &Path, frames: usize) -> Session {
        let (mut helper, _) = load(plugin);
        let (chain, chain_fd) = Chain::create().unwrap();
        let reply = helper.activate(RATE, frames as u32, 0, None, chain_fd.as_fd());
        assert!(matches!(reply, Ok(Reply::Activated { .. })), "{reply:?}");
        // `Activated` can arrive a moment before the audio thread has read
        // the cycle it starts from; a cycle stamped in between is never run.
        std::thread::sleep(Duration::from_millis(20));
        Session {
            helper,
            chain,
            _chain_fd: chain_fd,
            frames,
            cycle: 0,
        }
    }

    /// Run one cycle with `events` and return the stereo output.
    fn run(&mut self, events: &[Event]) -> [Vec<f32>; 2] {
        self.cycle += 1;
        let transport = Transport {
            frames: self.frames as u32,
            ..Transport::default()
        };
        // SAFETY: the chain is idle: every cycle is waited for below.
        unsafe {
            write_transport(&self.chain, transport);
            write_events(&self.chain, 0, events);
        }
        start_cycle(&self.chain, self.cycle, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let done = finish_cycle(&self.chain, self.cycle, Duration::ZERO, Some(deadline));
        assert!(done, "cycle {} timed out", self.cycle);
        // SAFETY: idle again.  Stage 0 reads buffer 0 and writes buffer 1.
        let [left, right] = unsafe { &*self.chain.buffer_ptr(1) };
        [left[..self.frames].to_vec(), right[..self.frames].to_vec()]
    }

    /// Run `blocks` cycles without events and return the left channel.
    fn run_on(&mut self, blocks: usize) -> Vec<f32> {
        (0..blocks)
            .flat_map(|_| {
                let [left, right] = self.run(&[]);
                assert_eq!(left, right);
                left
            })
            .collect()
    }
}

// ── Surge XT, on a machine that has it and a display ────────────────────────

#[test]
#[ignore = "needs ~/.clap/Surge XT.clap"]
fn surge_loads_with_its_parameters() {
    let (mut helper, desc) = load(&surge());
    assert!(desc.name.contains("Surge"), "{desc:?}");
    assert!(desc.is_instrument && desc.has_editor, "{desc:?}");
    let count = params(&mut helper).len();
    assert!(count > 100, "{count} parameters");
}

/// The strongest period of `signal` between 240 and 1000 Hz, as a frequency.
fn fundamental(signal: &[f32]) -> f64 {
    let correlation = |lag: usize| -> f64 {
        let pairs = signal.iter().zip(&signal[lag..]);
        pairs.map(|(a, b)| f64::from(a * b)).sum()
    };
    let lags = RATE as usize / 1000..=RATE as usize / 240;
    let lag = lags
        .max_by(|&a, &b| correlation(a).total_cmp(&correlation(b)))
        .unwrap();
    f64::from(RATE) / lag as f64
}

#[test]
#[ignore = "needs ~/.clap/Surge XT.clap"]
fn surge_plays_a4_at_440_hz() {
    let mut s = Session::start(&surge(), 512);
    let [mut tone, _] = s.run(&[event(0, EV_NOTE_ON, 69, 0.8)]);
    tone.extend(s.run_on(RATE as usize / 512));
    let peak = tone.iter().fold(0f32, |peak, v| peak.max(v.abs()));
    assert!(peak > 0.01, "peak {peak}");
    // Past the attack.
    let frequency = fundamental(&tone[tone.len() / 2..]);
    assert!((430.0..450.0).contains(&frequency), "{frequency} Hz");
}

#[test]
#[ignore = "needs ~/.clap/Surge XT.clap"]
fn surge_follows_pitch_bend_and_the_sustain_pedal() {
    // Surge bends two semitones either way unless told otherwise.
    for (bend, expected) in [(1.0, 493.9), (-1.0, 392.0)] {
        let mut s = Session::start(&surge(), 512);
        s.run(&[
            event(0, EV_PITCH_BEND, 0, bend),
            event(0, EV_NOTE_ON, 69, 0.8),
        ]);
        let tone = s.run_on(RATE as usize / 512);
        let frequency = fundamental(&tone[tone.len() / 2..]);
        assert!((frequency - expected).abs() < 8.0, "{bend}: {frequency} Hz");
    }
    // Controller 64 held down: the note outlives its note-off.
    for (pedal, sounds) in [(1.0, true), (0.0, false)] {
        let mut s = Session::start(&surge(), 512);
        s.run(&[event(0, EV_CC, 64, pedal), event(1, EV_NOTE_ON, 69, 0.8)]);
        s.run(&[event(0, EV_NOTE_OFF, 69, 0.0)]);
        s.run_on(RATE as usize / 512);
        let peak = s.run_on(8).iter().fold(0f32, |peak, v| peak.max(v.abs()));
        assert_eq!(peak > 0.01, sounds, "pedal {pedal}: peak {peak}");
    }
}

#[test]
#[ignore = "needs ~/.clap/Surge XT Effects.clap"]
fn surge_effects_hears_the_chain_input() {
    let effects = surge().with_file_name("Surge XT Effects.clap");
    assert!(!load(&effects).1.is_instrument);
    let mut s = Session::start(&effects, 512);
    let peak = |s: &mut Session| s.run_on(20).iter().fold(0f32, |peak, v| peak.max(v.abs()));
    assert_eq!(peak(&mut s), 0.0, "silence in, silence out");
    // SAFETY: the chain is idle, and stage 0 reads buffer 0.
    let input = unsafe { &mut *s.chain.buffer_ptr(0) };
    for (n, frame) in input[0].iter_mut().enumerate() {
        *frame = (TAU * 440.0 * n as f64 / f64::from(RATE)).sin() as f32 * 0.5;
    }
    input[1] = input[0];
    let heard = peak(&mut s);
    assert!(heard > 0.01, "peak {heard}");
}

#[test]
#[ignore = "needs ~/.clap/Surge XT.clap"]
fn surge_state_keeps_a_changed_parameter() {
    let mut s = Session::start(&surge(), 512);
    let before = params(&mut s.helper);
    let param = before
        .iter()
        .find(|p| p.automatable && p.steps == 0 && p.max > p.min)
        .expect("a continuous parameter");
    let range = param.max - param.min;
    let near = |a: f64, b: f64| (a - b).abs() < range * 1e-4;
    let mut target = param.min + 0.3 * range;
    if near(param.value, target) {
        target = param.min + 0.7 * range;
    }
    s.run(&[event(0, EV_PARAM, param.id, target)]);
    s.run_on(4);
    let saved = state(&mut s.helper);

    let (mut second, _) = load(&surge());
    second.request(Request::SetState, &saved).unwrap();
    let after = params(&mut second);
    let restored = after.iter().find(|p| p.id == param.id).unwrap();
    assert!(
        near(restored.value, target),
        "{}: {} is not {target}",
        restored.name,
        restored.value
    );
}

/// The window named `title` among the descendants of `parent`.
fn find_window(conn: &impl Connection, parent: Window, title: &[u8], depth: u32) -> Option<Window> {
    let children = conn.query_tree(parent).ok()?.reply().ok()?.children;
    children.into_iter().find_map(|window| {
        let name = conn
            .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        match depth {
            _ if name.value == title => Some(window),
            0 => None,
            _ => find_window(conn, window, title, depth - 1),
        }
    })
}

#[test]
#[ignore = "needs ~/.clap/Surge XT.clap and a display"]
fn surge_editor_embeds_and_paints() {
    let (mut helper, _) = load(&surge());
    let title = format!("km-host clap test {}", std::process::id());
    let (width, height) = open_editor(&mut helper, &title);
    assert!((200..5000).contains(&width) && (100..5000).contains(&height));
    // The helper serves the editor's timers and descriptors meanwhile.
    std::thread::sleep(Duration::from_secs(2));

    let (conn, screen) = x11rb::connect(None).expect("X display");
    let root = conn.setup().roots[screen].root;
    let window = find_window(&conn, root, title.as_bytes(), 3).expect("the helper's window");
    let children = conn.query_tree(window).unwrap().reply().unwrap().children;
    let editor = *children.first().expect("the editor's child window");
    let size = conn.get_geometry(editor).unwrap().reply().unwrap();
    let image = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            editor,
            0,
            0,
            size.width,
            size.height,
            !0,
        )
        .unwrap()
        .reply()
        .expect("the X server gives the editor's pixels");
    let (pixels, _) = image.data.as_chunks::<4>();
    let flat = pixels.iter().all(|p| p == &pixels[0]);
    assert!(!flat, "the editor is one flat colour");

    helper.request(Request::CloseEditor, &[]).unwrap();
    ping(&mut helper);
}

#[test]
#[ignore = "needs ~/.clap/Surge XT.clap and a display"]
fn surge_editor_reopens_twenty_times() {
    let (mut helper, _) = load(&surge());
    for round in 0..20 {
        open_editor(&mut helper, &format!("km-host clap test, round {round}"));
        helper.request(Request::CloseEditor, &[]).unwrap();
    }
    ping(&mut helper);
    assert!(!helper.exited());
}
