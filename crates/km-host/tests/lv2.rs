//! The LV2 backend against Surge XT, through real helper processes.  The
//! tests every format shares, on the in-repository test plugin, are in
//! `formats.rs`.  These need Surge XT installed in `~/.lv2` and are
//! ignored by default:
//! `cargo test -p km-host --features lv2 --test lv2 -- --ignored --test-threads=1`
#![cfg(feature = "lv2")]

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use km_ipc::client::HelperClient;
use km_ipc::handover::{finish_cycle, start_cycle, write_events, write_transport};
use km_ipc::shm::{
    Chain, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND, Event, LAYOUT, TRANSPORT_PLAYING,
    Transport,
};
use km_ipc::wire::{
    Edit, Format, Message, Notice, PROTOCOL, ParamInfo, PluginDesc, Reply, Request, read_frame,
    send_fd, write_frame,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, Window};

const SURGE: &str = "https://surge-synthesizer.github.io/lv2/surge-xt";
const RATE: u32 = 48_000;
const FRAMES: usize = 128;
/// Cycles in a second of audio.
const SECOND: usize = RATE as usize / FRAMES;

/// An installed bundle, or `None` (with the reason printed) to skip the test.
fn bundle(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("HOME")?)
        .join(".lv2")
        .join(name);
    if !path.is_dir() {
        eprintln!("skipped: {} is not installed", path.display());
        return None;
    }
    Some(path)
}

/// A helper with one plugin loaded, as stage 0 of its own chain.
struct Rig {
    helper: HelperClient,
    chain: Chain,
    chain_fd: OwnedFd,
    cycle: u32,
}

impl Rig {
    fn load(bundle: &Path, plugin_id: &str) -> (Rig, PluginDesc) {
        let mut helper =
            HelperClient::spawn(Path::new(env!("CARGO_BIN_EXE_km-host"))).expect("helper starts");
        let load = Request::Load {
            format: Format::Lv2,
            path: bundle.into(),
            plugin_id: plugin_id.into(),
        };
        let Reply::Loaded(desc) = helper.request(load, &[]).expect("plugin loads").0 else {
            panic!("no description");
        };
        let (chain, chain_fd) = Chain::create().unwrap();
        let rig = Rig {
            helper,
            chain,
            chain_fd,
            cycle: 0,
        };
        (rig, desc)
    }

    fn surge() -> Option<(Rig, PluginDesc)> {
        Some(Rig::load(&bundle("Surge XT.lv2")?, SURGE))
    }

    fn activate(&mut self) -> u32 {
        let fd = self.chain_fd.as_fd();
        match self.helper.activate(RATE, FRAMES as u32, 0, None, fd) {
            Ok(Reply::Activated { latency, .. }) => latency,
            other => panic!("not activated: {other:?}"),
        }
    }

    /// Run `cycles` blocks; `events` go into the first one and `input` (a
    /// constant-free signal generator) into every one.  Returns the left
    /// channel.
    fn run(&mut self, cycles: usize, events: &[Event], input: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut left = Vec::new();
        for i in 0..cycles {
            self.cycle += 1;
            // 120 BPM in 4/4, playing from the top.
            let beat = left.len() as f64 / f64::from(RATE) * 2.0;
            let transport = Transport {
                flags: TRANSPORT_PLAYING,
                frames: FRAMES as u32,
                sample_pos: left.len() as i64,
                tempo: 120.0,
                beat,
                bar_beat: (beat / 4.0).floor() * 4.0,
                bar: (beat / 4.0) as i32,
                sig_num: 4,
                sig_den: 4,
            };
            // SAFETY: the chain is idle: the previous cycle was seen finished.
            unsafe {
                write_transport(&self.chain, transport);
                write_events(&self.chain, 0, if i == 0 { events } else { &[] });
                let [l, r] = &mut *self.chain.buffer_ptr(0);
                for (frame, (l, r)) in l.iter_mut().zip(r).take(FRAMES).enumerate() {
                    let sample = input(left.len() + frame);
                    (*l, *r) = (sample, sample);
                }
            }
            start_cycle(&self.chain, self.cycle, 0);
            let deadline = Instant::now() + Duration::from_secs(10);
            let done = finish_cycle(&self.chain, self.cycle, Duration::ZERO, Some(deadline));
            assert!(done, "cycle {} did not finish", self.cycle);
            // SAFETY: idle again; stage 0 reads buffer 0 and writes buffer 1.
            left.extend_from_slice(unsafe { &(&(*self.chain.buffer_ptr(1)))[0][..FRAMES] });
        }
        left
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        match self.helper.request(Request::GetParams, &[]).unwrap().0 {
            Reply::Params { params } => params,
            other => panic!("no parameters: {other:?}"),
        }
    }

    fn alive(&mut self) -> bool {
        matches!(
            self.helper.request(Request::Ping, &[]),
            Ok((Reply::Pong, _))
        )
    }
}

fn silence(_: usize) -> f32 {
    0.0
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |max, s| max.max(s.abs()))
}

fn note_on(key: u8) -> Event {
    Event {
        kind: EV_NOTE_ON,
        key,
        value: 0.8,
        ..Event::default()
    }
}

fn set_param(id: u32, value: f64) -> Event {
    Event {
        kind: EV_PARAM,
        id,
        value,
        ..Event::default()
    }
}

/// The frequency between 100 and 2000 Hz that `samples` carry most of.
fn strongest_frequency(samples: &[f32]) -> f64 {
    let power = |hz: f64| {
        // Goertzel: the signal's power at one frequency.
        let coefficient = 2.0 * (std::f64::consts::TAU * hz / f64::from(RATE)).cos();
        let (mut s1, mut s2) = (0.0, 0.0);
        for &sample in samples {
            (s1, s2) = (f64::from(sample) + coefficient * s1 - s2, s1);
        }
        s1 * s1 + s2 * s2 - coefficient * s1 * s2
    };
    let candidates = (100..2000).map(f64::from);
    candidates
        .max_by(|a, b| power(*a).total_cmp(&power(*b)))
        .unwrap()
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2"]
fn surge_loads_as_an_instrument_with_an_editor() {
    let started = Instant::now();
    let Some((_rig, desc)) = Rig::surge() else {
        return;
    };
    eprintln!(
        "helper started and bundle loaded in {:?}",
        started.elapsed()
    );
    assert_eq!(desc.id, SURGE);
    assert_eq!(desc.name, "Surge XT");
    assert_eq!(desc.vendor, "Surge Synth Team");
    assert!(desc.is_instrument);
    assert!(desc.has_editor);
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2"]
fn surge_lists_its_parameters() {
    let Some((mut rig, _)) = Rig::surge() else {
        return;
    };
    let params = rig.params();
    assert!(params.len() > 100, "{} parameters", params.len());
    for (index, p) in params.iter().enumerate() {
        assert_eq!(p.id as usize, index);
        assert!(!p.name.is_empty(), "parameter {index} has no name");
        assert!(p.min < p.max || p.steps > 0, "{p:?}");
        assert!(p.automatable);
    }
    assert!(params.iter().any(|p| p.group == "Root/Macros"), "no groups");
    // The ids mean the same in every helper.
    let (mut other, _) = Rig::surge().unwrap();
    assert_eq!(other.params(), params);
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2"]
fn a_note_sounds_at_its_pitch() {
    let Some((mut rig, _)) = Rig::surge() else {
        return;
    };
    rig.activate();
    assert!(
        peak(&rig.run(SECOND / 4, &[], silence)) < 1e-4,
        "not silent"
    );
    let sound = rig.run(SECOND, &[note_on(69)], silence);
    assert!(peak(&sound) > 0.01, "peak {}", peak(&sound));
    let hz = strongest_frequency(&sound[sound.len() / 2..]);
    assert!((hz - 440.0).abs() <= 3.0, "{hz} Hz");
    let bend = Event {
        kind: EV_PITCH_BEND,
        value: 1.0,
        ..Event::default()
    };
    let bent = rig.run(SECOND / 2, &[bend], silence);
    let hz = strongest_frequency(&bent[bent.len() / 2..]);
    assert!(hz > 460.0, "bent up to {hz} Hz");
    let off = Event {
        kind: EV_NOTE_OFF,
        key: 69,
        ..Event::default()
    };
    let tail = rig.run(SECOND, &[off], silence);
    assert!(peak(&tail[tail.len() / 2..]) < 1e-4, "the note hangs");
    // Surge repeats its bypass value with every block; that is not an edit.
    assert!(rig.alive());
    let edits = |n: &&Notice| matches!(n, Notice::ParamEdit { .. });
    assert_eq!(rig.helper.notices.iter().filter(edits).count(), 0);
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2"]
fn a_parameter_change_reaches_the_plugin_and_is_reported() {
    let Some((mut rig, _)) = Rig::surge() else {
        return;
    };
    rig.activate();
    let volume = rig.params();
    let volume = volume.iter().find(|p| p.name == "Global Volume").unwrap();
    assert_eq!(volume.steps, 0, "not continuous");
    let loud = peak(&rig.run(SECOND / 2, &[note_on(69)], silence));
    rig.run(SECOND / 2, &[set_param(volume.id, 0.05)], silence);
    let quiet = peak(&rig.run(SECOND / 4, &[], silence));
    assert!(rig.alive());
    assert!(quiet < loud * 0.5, "peak {loud} before, {quiet} after");
    let now = rig.params()[volume.id as usize].value;
    assert!((now - 0.05).abs() < 1e-6, "reported {now}");

    // A change the plugin makes itself comes back as an edit.  Surge's
    // bypass parameter follows the host's "enabled" port, so it snaps back
    // when set, and says so.
    let bypass = rig.params();
    let bypass = bypass
        .iter()
        .find(|p| p.name == "Bypass Surge XT")
        .unwrap()
        .id;
    rig.run(SECOND / 8, &[set_param(bypass, 1.0)], silence);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.params()[bypass as usize].value, 0.0);
    let snapped_back = Notice::ParamEdit {
        id: bypass,
        edit: Edit::Value(0.0),
    };
    assert_eq!(rig.helper.notices.make_contiguous(), [snapped_back]);
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2"]
fn state_restores_in_another_helper() {
    let Some((mut first, _)) = Rig::surge() else {
        return;
    };
    first.activate();
    let volume = first.params();
    let volume = volume
        .iter()
        .find(|p| p.name == "Global Volume")
        .unwrap()
        .id as usize;
    let default = peak(&first.run(SECOND / 2, &[note_on(69)], silence));
    first.run(SECOND / 4, &[set_param(volume as u32, 0.125)], silence);
    let (reply, state) = first.helper.request(Request::GetState, &[]).unwrap();
    assert_eq!(reply, Reply::State);
    assert!(std::str::from_utf8(&state).is_ok_and(|text| text.contains(SURGE)));

    // The second helper gets the state before it is activated, so the
    // plugin is instantiated twice and the state must survive that too.
    let (mut second, _) = Rig::surge().unwrap();
    let before = second.params()[volume].value;
    assert!((before - 0.125).abs() > 0.01, "already {before}");
    let reply = second.helper.request(Request::SetState, &state).unwrap().0;
    assert_eq!(reply, Reply::Ok);
    let after = second.params()[volume].value;
    assert!((after - 0.125).abs() < 1e-6, "restored {after}");
    second.activate();
    let after = second.params()[volume].value;
    assert!((after - 0.125).abs() < 1e-6, "activated {after}");
    // And the plugin itself has it: the same note is much quieter.
    let restored = peak(&second.run(SECOND / 2, &[note_on(69)], silence));
    assert!(restored > 0.0, "silent");
    assert!(
        restored < default * 0.5,
        "{restored} restored, {default} default"
    );
    // Restoring again, now with the audio thread running, does no harm.
    let reply = second.helper.request(Request::SetState, &state).unwrap().0;
    assert_eq!(reply, Reply::Ok);
    second.run(SECOND / 4, &[], silence);
    assert!(second.alive());
}

#[test]
#[ignore = "needs Surge XT Effects in ~/.lv2"]
fn the_effect_passes_audio_through() {
    let Some(path) = bundle("Surge XT Effects.lv2") else {
        return;
    };
    let (mut rig, desc) = Rig::load(&path, "");
    assert_eq!(desc.name, "Surge XT Effects");
    assert!(!desc.is_instrument);
    rig.activate();
    let sine = |frame: usize| (frame as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin();
    let out = rig.run(SECOND / 2, &[], sine);
    assert!(peak(&out[out.len() / 2..]) > 0.05, "peak {}", peak(&out));
    assert!(out.iter().all(|s| s.is_finite()));
}

/// The window titled `title` among `window` and everything inside it.
fn find_window(conn: &impl Connection, window: Window, title: &str) -> Option<Window> {
    let name = conn
        .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    if name.value == title.as_bytes() {
        return Some(window);
    }
    let children = conn.query_tree(window).ok()?.reply().ok()?.children;
    children
        .into_iter()
        .find_map(|child| find_window(conn, child, title))
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2 and an X display"]
fn the_editor_opens_paints_and_survives_reopening() {
    let Some((mut rig, _)) = Rig::surge() else {
        return;
    };
    let title = format!("km-lv2-test-{}", std::process::id());
    let open = |rig: &mut Rig| {
        let open = Request::OpenEditor {
            title: title.clone(),
            restored: false,
        };
        match rig.helper.request(open, &[]) {
            Ok((Reply::EditorOpened { width, height }, _)) => (width, height),
            other => panic!("editor did not open: {other:?}"),
        }
    };
    let close = |rig: &mut Rig| {
        let reply = rig.helper.request(Request::CloseEditor, &[]).unwrap().0;
        assert_eq!(reply, Reply::Ok);
    };

    let (width, height) = open(&mut rig);
    assert!((300..4000).contains(&width), "width {width}");
    assert!((200..4000).contains(&height), "height {height}");
    std::thread::sleep(Duration::from_secs(2));
    assert!(rig.alive());

    let (conn, screen) = x11rb::connect(None).expect("an X display");
    let root = conn.setup().roots[screen].root;
    let window = find_window(&conn, root, &title).expect("the helper's window");
    let children = conn.query_tree(window).unwrap().reply().unwrap().children;
    assert!(!children.is_empty(), "the plugin made no window in ours");
    let size = conn.get_geometry(children[0]).unwrap().reply().unwrap();
    assert_eq!(
        (u32::from(size.width), u32::from(size.height)),
        (width, height)
    );
    let image = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            children[0],
            0,
            0,
            size.width,
            size.height,
            !0,
        )
        .unwrap()
        .reply();
    match image {
        Ok(image) => {
            let (pixels, _) = image.data.as_chunks::<4>();
            let painted = pixels.iter().filter(|pixel| **pixel != pixels[0]).count();
            eprintln!("editor {width}x{height}: {painted} pixels differ from the first");
            assert!(painted > 0, "the editor is one flat colour");
        }
        Err(e) => eprintln!("the X server refused a screenshot, painting not checked: {e}"),
    }

    for _ in 0..20 {
        close(&mut rig);
        assert_eq!(open(&mut rig), (width, height));
    }
    close(&mut rig);
    assert!(rig.alive());
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2 and an X display"]
fn a_busy_helper_reloads_and_quits_cleanly() {
    let Some(path) = bundle("Surge XT.lv2") else {
        return;
    };
    // By hand, not through `HelperClient`: this is about the exit status.
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_km-host"))
        .arg("run")
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .spawn()
        .unwrap();
    let (_chain, chain_fd) = Chain::create().unwrap();
    let mut seq = 0;
    let mut ask = |body: Request| {
        seq += 1;
        let with_chain = matches!(body, Request::Activate { .. });
        let msg = Message::Request {
            seq,
            body,
            params_after_load: false,
        };
        write_frame(&mut ours, &msg, &[]).unwrap();
        if with_chain {
            send_fd(ours.as_fd(), chain_fd.as_fd()).unwrap();
        }
        loop {
            if let (Message::Reply { body, .. }, _) = read_frame(&mut ours).unwrap() {
                return body;
            }
        }
    };
    let hello = Request::Hello {
        protocol: PROTOCOL,
        layout: LAYOUT,
    };
    assert_eq!(ask(hello), Reply::Ok);
    // The second load drops the first plugin while its editor is open and
    // its audio thread runs; quitting does the same to the second.
    for _ in 0..2 {
        let load = Request::Load {
            format: Format::Lv2,
            path: path.clone(),
            plugin_id: SURGE.into(),
        };
        assert!(matches!(ask(load), Reply::Loaded(_)));
        let activate = Request::Activate {
            sample_rate: RATE,
            max_frames: FRAMES as u32,
            stage: 0,
            cpu: None,
        };
        assert!(matches!(ask(activate), Reply::Activated { .. }));
        let open = Request::OpenEditor {
            title: "km-lv2-quit".into(),
            restored: false,
        };
        assert!(matches!(ask(open), Reply::EditorOpened { .. }));
    }
    assert_eq!(ask(Request::Quit), Reply::Ok);
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() > deadline => panic!("the helper did not exit"),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    assert!(status.success(), "the helper ended with {status}");
}
