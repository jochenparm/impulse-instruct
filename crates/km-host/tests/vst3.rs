//! The VST3 backend against Surge XT in real helper processes.  The tests
//! every format shares, on the in-repository test plugin, are in
//! `formats.rs`.  These need Surge XT in `~/.vst3` (and, for the editor, an
//! X display) and are ignored by default:
//!
//! ```text
//! cargo test -p km-host --test vst3 -- --ignored --test-threads=1
//! ```

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use km_ipc::client::HelperClient;
use km_ipc::handover::{finish_cycle, start_cycle, write_events, write_transport};
use km_ipc::shm::{
    Chain, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND, Event, LAYOUT, TAIL,
    TRANSPORT_PLAYING, Transport,
};
use km_ipc::wire::{
    Format, Message, PROTOCOL, ParamInfo, PluginDesc, Reply, Request, read_frame, send_fd,
    write_frame,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, Window};

const SYNTH: &str = "Surge XT.vst3";
const EFFECT: &str = "Surge XT Effects.vst3";
const RATE: u32 = 48_000;
const FRAMES: usize = 128;

/// The installed bundle, or `None` (with the reason printed) to skip.
fn bundle(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("HOME")?)
        .join(".vst3")
        .join(name);
    if !path.is_dir() {
        eprintln!("skipped: {} is not installed", path.display());
        return None;
    }
    Some(path)
}

fn helper() -> HelperClient {
    HelperClient::spawn(Path::new(env!("CARGO_BIN_EXE_km-host"))).expect("helper starts")
}

fn load(helper: &mut HelperClient, bundle: &Path) -> PluginDesc {
    let request = Request::Load {
        format: Format::Vst3,
        path: bundle.into(),
        plugin_id: String::new(),
    };
    match helper.request(request, &[]).expect("plugin loads").0 {
        Reply::Loaded(desc) => desc,
        other => panic!("unexpected reply to Load: {other:?}"),
    }
}

fn params(helper: &mut HelperClient) -> Vec<ParamInfo> {
    match helper.request(Request::GetParams, &[]).expect("params").0 {
        Reply::Params { params } => params,
        other => panic!("unexpected reply to GetParams: {other:?}"),
    }
}

fn ping(helper: &mut HelperClient) {
    assert_eq!(
        helper.request(Request::Ping, &[]).expect("helper alive").0,
        Reply::Pong
    );
}

/// A helper whose plugin runs as the only stage of a chain.
struct Rig {
    helper: HelperClient,
    chain: Chain,
    _fd: OwnedFd,
    cycle: u32,
    position: i64,
}

impl Rig {
    fn new(mut helper: HelperClient) -> Rig {
        let (chain, fd) = Chain::create().unwrap();
        // The stage reads buffer 0 and writes buffer 1.
        chain.stages[0].io.store(0, Ordering::Relaxed);
        chain.stages[0].next.store(TAIL, Ordering::Relaxed);
        let reply = helper
            .activate(RATE, FRAMES as u32, 0, None, fd.as_fd())
            .expect("plugin activates");
        assert!(matches!(reply, Reply::Activated { .. }), "{reply:?}");
        Rig {
            helper,
            chain,
            _fd: fd,
            cycle: 0,
            position: 0,
        }
    }

    /// Run one block with `events`, feeding `input(sample position)` to
    /// both channels; returns the left and right output.
    fn block(&mut self, events: &[Event], input: impl Fn(i64) -> f32) -> [Vec<f32>; 2] {
        let beat = self.position as f64 / f64::from(RATE) * 2.0;
        let transport = Transport {
            flags: TRANSPORT_PLAYING,
            frames: FRAMES as u32,
            sample_pos: self.position,
            tempo: 120.0,
            beat,
            bar_beat: (beat / 4.0).floor() * 4.0,
            bar: (beat / 4.0) as i32,
            sig_num: 4,
            sig_den: 4,
        };
        // SAFETY: the chain is idle: no cycle has run yet, or the previous
        // one was seen finished below.
        unsafe {
            write_transport(&self.chain, transport);
            assert_eq!(write_events(&self.chain, 0, events), events.len());
            let [left, right] = &mut *self.chain.buffer_ptr(0);
            for (frame, (l, r)) in left.iter_mut().zip(right).take(FRAMES).enumerate() {
                *l = input(self.position + frame as i64);
                *r = *l;
            }
        }
        self.cycle += 1;
        start_cycle(&self.chain, self.cycle, 0);
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(
            finish_cycle(&self.chain, self.cycle, Duration::ZERO, Some(deadline)),
            "cycle {} was not finished (helper {})",
            self.cycle,
            if self.helper.exited() {
                "died"
            } else {
                "hangs"
            }
        );
        self.position += FRAMES as i64;
        // SAFETY: idle again.
        let output = unsafe { &*self.chain.buffer_ptr(1) };
        [output[0][..FRAMES].to_vec(), output[1][..FRAMES].to_vec()]
    }

    /// Run `seconds` of blocks, the first with `events`; returns the left
    /// output.
    fn run(&mut self, seconds: f32, events: &[Event], input: impl Fn(i64) -> f32) -> Vec<f32> {
        let blocks = (seconds * RATE as f32) as usize / FRAMES;
        let mut left = Vec::with_capacity(blocks * FRAMES);
        for block in 0..blocks {
            let events = if block == 0 { events } else { &[] };
            left.extend(self.block(events, &input)[0].iter());
        }
        left
    }
}

fn silence(_: i64) -> f32 {
    0.0
}

fn rms(signal: &[f32]) -> f32 {
    (signal.iter().map(|s| s * s).sum::<f32>() / signal.len() as f32).sqrt()
}

/// The fundamental of a periodic signal in Hz (20 Hz to 2 kHz): the
/// shortest lag at which it matches itself about as well as it ever does.
fn fundamental(signal: &[f32]) -> f32 {
    let lags = RATE as usize / 2000..=RATE as usize / 20;
    let window = signal.len() - lags.end() - 1;
    let match_at = |lag: usize| -> f32 {
        (0..window)
            .map(|i| signal[i] * signal[i + lag])
            .sum::<f32>()
    };
    let best = lags.clone().map(match_at).fold(f32::MIN, f32::max);
    let mut period = lags
        .clone()
        .find(|&lag| match_at(lag) >= 0.9 * best)
        .unwrap();
    // Up to the top of that peak.
    while match_at(period + 1) > match_at(period) {
        period += 1;
    }
    RATE as f32 / period as f32
}

/// A continuous parameter of the plugin, and a plain value far from its
/// current one.
fn parameter_to_move(helper: &mut HelperClient) -> (ParamInfo, f64) {
    let param = params(helper)
        .into_iter()
        .find(|p| p.steps == 0 && p.automatable && p.max > p.min)
        .expect("a continuous automatable parameter");
    let range = param.max - param.min;
    let position = if (param.value - param.min) / range < 0.5 {
        0.75
    } else {
        0.25
    };
    let target = param.min + position * range;
    (param, target)
}

fn value_of(helper: &mut HelperClient, id: u32) -> f64 {
    params(helper)
        .into_iter()
        .find(|p| p.id == id)
        .expect("the parameter is still there")
        .value
}

/// Move parameter `id` to the plain value `target` through the chain.
fn automate(rig: &mut Rig, id: u32, target: f64) {
    let change = Event {
        offset: 10,
        kind: EV_PARAM,
        id,
        value: target,
        ..Event::default()
    };
    rig.block(&[change], silence);
    rig.block(&[], silence);
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3"]
fn load_reports_an_instrument_with_editor() {
    let Some(bundle) = bundle(SYNTH) else { return };
    let mut helper = helper();
    let desc = load(&mut helper, &bundle);
    assert_eq!(desc.name, "Surge XT");
    assert!(desc.is_instrument, "{desc:?}");
    assert!(desc.has_editor, "{desc:?}");
    assert_eq!(desc.id.len(), 32, "{desc:?}");
    assert!(
        !desc.vendor.is_empty() && !desc.version.is_empty(),
        "{desc:?}"
    );

    // By its class id; this also takes the first instance down again
    // (terminate, release, ModuleExit) inside the same process.
    let by_id = Request::Load {
        format: Format::Vst3,
        path: bundle.clone(),
        plugin_id: desc.id.to_lowercase(),
    };
    assert_eq!(helper.request(by_id, &[]).unwrap().0, Reply::Loaded(desc));
    let unknown = Request::Load {
        format: Format::Vst3,
        path: bundle,
        plugin_id: "0".repeat(32),
    };
    assert!(helper.request(unknown, &[]).is_err());
    ping(&mut helper);
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3"]
fn parameters_have_names_and_ranges() {
    let Some(bundle) = bundle(SYNTH) else { return };
    let mut helper = helper();
    load(&mut helper, &bundle);
    let params = params(&mut helper);
    assert!(params.len() > 100, "{} parameters", params.len());
    for p in &params {
        assert!(!p.name.is_empty(), "{p:?}");
        assert!(p.min < p.max || p.steps > 0, "{p:?}");
        assert!((p.min..=p.max).contains(&p.value), "{p:?}");
    }
    let mut ids: Vec<u32> = params.iter().map(|p| p.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), params.len(), "parameter ids are unique");
    let grouped = params.iter().filter(|p| !p.group.is_empty()).count();
    let automatable = params.iter().filter(|p| p.automatable).count();
    eprintln!(
        "{} parameters, {automatable} automatable, {grouped} in a group; first: {:?}",
        params.len(),
        params[0]
    );
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3"]
fn a_note_sounds_at_its_pitch_and_decays_after_its_end() {
    let Some(bundle) = bundle(SYNTH) else { return };
    let mut helper = helper();
    load(&mut helper, &bundle);
    let mut rig = Rig::new(helper);
    let note = Event {
        offset: 5,
        kind: EV_NOTE_ON,
        chan: 0,
        key: 69,
        value: 0.8,
        ..Event::default()
    };
    let sound = rig.run(1.0, &[note], silence);
    let level = rms(&sound[sound.len() / 2..]);
    assert!(level > 1e-3, "a held note is silent (rms {level})");
    let pitch = fundamental(&sound[sound.len() - 16_384..]);
    assert!(
        (435.0..445.0).contains(&pitch),
        "key 69 sounds at {pitch} Hz"
    );

    // A pitch bend reaches the plugin through its controller mapping; all
    // the way up is two semitones in Surge's initial patch.
    let bend = |value| Event {
        kind: EV_PITCH_BEND,
        value,
        ..Event::default()
    };
    let bent = rig.run(0.5, &[bend(1.0)], silence);
    let pitch = fundamental(&bent[bent.len() - 16_384..]);
    assert!(
        (485.0..503.0).contains(&pitch),
        "bent two semitones up, key 69 sounds at {pitch} Hz"
    );

    let end = Event {
        kind: EV_NOTE_OFF,
        value: 0.0,
        ..note
    };
    let tail = rig.run(4.0, &[end, bend(0.0)], silence);
    let rest = rms(&tail[tail.len() - RATE as usize / 10..]);
    assert!(
        rest < level / 1000.0,
        "the note still sounds 4 s after its end (rms {rest}, held {level})"
    );

    // Deactivated and activated again on a new chain, it plays again.
    let Rig { mut helper, .. } = rig;
    assert_eq!(
        helper.request(Request::Deactivate, &[]).unwrap().0,
        Reply::Ok
    );
    let mut rig = Rig::new(helper);
    let again = rig.run(0.5, &[note], silence);
    let level_again = rms(&again[again.len() / 2..]);
    assert!(
        level_again > level / 2.0,
        "after reactivation: rms {level_again}"
    );
    ping(&mut rig.helper);
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3"]
fn automation_reaches_the_plugin_and_shows_in_its_parameters() {
    let Some(bundle) = bundle(SYNTH) else { return };
    let mut helper = helper();
    load(&mut helper, &bundle);
    let (param, target) = parameter_to_move(&mut helper);
    let mut rig = Rig::new(helper);
    automate(&mut rig, param.id, target);
    assert!(!rig.helper.exited());
    let value = value_of(&mut rig.helper, param.id);
    let tolerance = (param.max - param.min) * 0.01;
    assert!(
        (value - target).abs() <= tolerance,
        "{} was {}, set to {target}, reads {value}",
        param.name,
        param.value
    );
    // A change for a parameter that does not exist is not an error either.
    automate(&mut rig, u32::MAX - 1, 0.5);
    ping(&mut rig.helper);
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3"]
fn state_carries_a_changed_parameter_into_another_helper() {
    let Some(bundle) = bundle(SYNTH) else { return };
    let mut helper = helper();
    load(&mut helper, &bundle);
    let (param, target) = parameter_to_move(&mut helper);
    let mut rig = Rig::new(helper);
    automate(&mut rig, param.id, target);
    let (reply, state) = rig.helper.request(Request::GetState, &[]).unwrap();
    assert_eq!(reply, Reply::State);
    assert!(state.len() > 16, "a state of {} bytes", state.len());

    let mut other = self::helper();
    load(&mut other, &bundle);
    let tolerance = (param.max - param.min) * 0.01;
    let fresh = value_of(&mut other, param.id);
    assert!(
        (fresh - target).abs() > tolerance,
        "{fresh} before SetState"
    );
    // Not a state of ours: refused, and the helper lives on.
    assert!(other.request(Request::SetState, b"not a state").is_err());
    assert!(
        other
            .request(Request::SetState, &state[..state.len() - 1])
            .is_err()
    );
    assert_eq!(value_of(&mut other, param.id), fresh);
    assert_eq!(
        other.request(Request::SetState, &state).unwrap().0,
        Reply::Ok
    );
    let restored = value_of(&mut other, param.id);
    assert!(
        (restored - target).abs() <= tolerance,
        "{} was set to {target}, restored as {restored}",
        param.name
    );
}

#[test]
#[ignore = "needs Surge XT Effects in ~/.vst3"]
fn an_effect_passes_its_input_on() {
    let Some(bundle) = bundle(EFFECT) else { return };
    let mut helper = helper();
    let desc = load(&mut helper, &bundle);
    assert!(!desc.is_instrument, "{desc:?}");
    let mut rig = Rig::new(helper);
    let sine = |position: i64| {
        let phase = position as f32 * 440.0 / RATE as f32;
        0.25 * (phase * std::f32::consts::TAU).sin()
    };
    let quiet = rms(&rig.run(0.5, &[], silence));
    let loud = rms(&rig.run(1.0, &[], sine));
    assert!(loud > 1e-2, "the effect swallows its input (rms {loud})");
    assert!(quiet < loud / 10.0, "output without input (rms {quiet})");
    ping(&mut rig.helper);
}

/// The window titled `title`, wherever a window manager has put it.
fn find_window(conn: &impl Connection, parent: Window, title: &str, depth: u32) -> Option<Window> {
    let name = conn
        .get_property(false, parent, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    if name.value == title.as_bytes() {
        return Some(parent);
    }
    if depth == 0 {
        return None;
    }
    let children = conn.query_tree(parent).ok()?.reply().ok()?.children;
    children
        .into_iter()
        .find_map(|child| find_window(conn, child, title, depth - 1))
}

fn descendants(conn: &impl Connection, window: Window, into: &mut Vec<Window>) {
    let Some(tree) = conn.query_tree(window).ok().and_then(|c| c.reply().ok()) else {
        return;
    };
    for child in tree.children {
        into.push(child);
        descendants(conn, child, into);
    }
}

/// Whether any of `windows` shows more than one colour.  `Err` if the
/// server let us read none of them.
fn painted(conn: &impl Connection, windows: &[Window]) -> Result<bool, String> {
    let mut refusal = String::from("no window to read");
    let mut read_any = false;
    for &window in windows {
        let image = conn
            .get_geometry(window)
            .map_err(|e| e.to_string())
            .and_then(|c| c.reply().map_err(|e| e.to_string()))
            .and_then(|g| {
                conn.get_image(ImageFormat::Z_PIXMAP, window, 0, 0, g.width, g.height, !0)
                    .map_err(|e| e.to_string())
            })
            .and_then(|c| c.reply().map_err(|e| e.to_string()));
        match image {
            Ok(image) => {
                read_any = true;
                // 24 and 32 bit deep windows both come as 4 bytes a pixel.
                let (pixels, _) = image.data.as_chunks::<4>();
                if pixels.iter().any(|pixel| Some(pixel) != pixels.first()) {
                    return Ok(true);
                }
            }
            Err(e) => refusal = e,
        }
    }
    if read_any { Ok(false) } else { Err(refusal) }
}

fn open_editor(helper: &mut HelperClient, title: &str) -> (u32, u32) {
    let request = Request::OpenEditor {
        title: title.into(),
        restored: false,
    };
    match helper.request(request, &[]).expect("editor opens").0 {
        Reply::EditorOpened { width, height } => (width, height),
        other => panic!("unexpected reply to OpenEditor: {other:?}"),
    }
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3 and an X display"]
fn the_editor_opens_paints_and_survives_reopening() {
    let Some(bundle) = bundle(SYNTH) else { return };
    let mut helper = helper();
    load(&mut helper, &bundle);
    let title = format!("km-host vst3 test {}", std::process::id());
    let (width, height) = open_editor(&mut helper, &title);
    assert!(
        (200..=4000).contains(&width) && (100..=4000).contains(&height),
        "an editor of {width}x{height}"
    );
    // The editor draws from the helper's run loop, which turns on its own.
    std::thread::sleep(Duration::from_secs(2));
    ping(&mut helper);

    let (conn, screen) = x11rb::connect(None).expect("X display");
    let root = conn.setup().roots[screen].root;
    let window =
        find_window(&conn, root, &title, 4).expect("the helper's window is on the display");
    let mut inside = Vec::new();
    descendants(&conn, window, &mut inside);
    assert!(!inside.is_empty(), "the plugin put no window into ours");
    inside.push(window);
    match painted(&conn, &inside) {
        Ok(true) => {}
        Ok(false) => panic!("the editor's window is all one colour"),
        // XWayland does not let every client read window contents.
        Err(e) => eprintln!("pixels not checked, the X server refused get_image: {e}"),
    }

    assert_eq!(
        helper.request(Request::CloseEditor, &[]).unwrap().0,
        Reply::Ok
    );
    ping(&mut helper);
    for round in 0..20 {
        let size = open_editor(&mut helper, &title);
        assert_eq!(size, (width, height), "round {round}");
        // Sometimes straight away, sometimes after the editor has drawn.
        std::thread::sleep(Duration::from_millis(if round % 2 == 0 { 0 } else { 150 }));
        assert_eq!(
            helper.request(Request::CloseEditor, &[]).unwrap().0,
            Reply::Ok
        );
        assert!(!helper.exited(), "the helper died in round {round}");
    }
    ping(&mut helper);
    eprintln!(
        "editor {width}x{height}, {} windows inside ours; notices meanwhile: {:?}",
        inside.len() - 1,
        helper.notices
    );

    // Taking the plugin down after its editor was used must work as well.
    assert_eq!(load(&mut helper, &bundle).name, "Surge XT");
    ping(&mut helper);
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3 and an X display"]
fn quitting_while_active_with_the_editor_open_is_a_clean_exit() {
    let Some(bundle) = bundle(SYNTH) else { return };
    // Not through `HelperClient`, whose drop kills the helper: how the
    // helper ends by itself is the point.
    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_km-host"))
        .arg("run")
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .spawn()
        .expect("helper starts");
    let mut seq = 0;
    let mut send = |body: Request| {
        seq += 1;
        let msg = Message::Request {
            seq,
            body,
            params_after_load: false,
        };
        write_frame(&mut &ours, &msg, &[]).unwrap();
    };
    let reply = || loop {
        if let (Message::Reply { body, .. }, _) = read_frame(&mut &ours).unwrap() {
            return body;
        }
    };
    send(Request::Hello {
        protocol: PROTOCOL,
        layout: LAYOUT,
    });
    assert_eq!(reply(), Reply::Ok);
    send(Request::Load {
        format: Format::Vst3,
        path: bundle,
        plugin_id: String::new(),
    });
    assert!(matches!(reply(), Reply::Loaded(_)));
    let (_chain, fd) = Chain::create().unwrap();
    send(Request::Activate {
        sample_rate: RATE,
        max_frames: FRAMES as u32,
        stage: 0,
        cpu: None,
    });
    send_fd(ours.as_fd(), fd.as_fd()).unwrap();
    assert!(matches!(reply(), Reply::Activated { .. }));
    send(Request::OpenEditor {
        title: "km-host vst3 quit test".into(),
        restored: false,
    });
    assert!(matches!(reply(), Reply::EditorOpened { .. }));
    std::thread::sleep(Duration::from_millis(300));
    send(Request::Quit);
    assert_eq!(reply(), Reply::Ok);

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the helper hangs in its exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "the helper ended with {status}");
}
