// ─── tests/engine_tests.rs ───────────────────────────────────────────────────
// The plugin engine against real helper processes hosting the in-repository
// test plugin, whose note is a cosine from phase 0 on the note-on's frame.
// The engine is driven block by block, as the sound card would.  These
// tests need the helper binary: `cargo build -p km-host`.  Without it they
// are skipped with a note, except in CI, where they fail.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use km_ipc::shm::Chain;
use km_ipc::wire::{Format, PluginDesc};

use crate::command::{At, Author, Command, NoteSpec, Session, Transaction};
use crate::conductor::{self, Handle};
use crate::engine::device::{DeviceInfo, names_device, parse_cpu_list, pick_cpu};
use crate::engine::registry::{self, Blocked, Cache, Entry, Found, Registry, Scanned};
use crate::engine::supervisor::{
    self, Config, Running, RunningStage, SlotState, StripInfo, Supervisor,
};
use crate::engine::{Engine, StripStatus, plan_rings};
use crate::model::{InsertId, StripRef, TrackId};

pub(super) const SINE: &str = "clap:kapellmeister.test.sine";
/// The test plugin's effect: a 100-frame delay with a gain.
pub(super) const DELAY: &str = "clap:kapellmeister.test.delay";
/// The delay without the state extension.
pub(super) const PLAIN: &str = "clap:kapellmeister.test.plain";
const RATE: u32 = 48_000;
/// The safety limiter's delay at 48 kHz (0.5 ms).
const LIMITER_DELAY: usize = 24;
/// Samples per tick at 120 BPM and 48 kHz.
const SAMPLES_PER_TICK: usize = 25;
const TRACK: TrackId = TrackId(0);

#[path = "g2_boundary_fallback.rs"]
mod g2_boundary_fallback;
#[path = "g2_boundary_params.rs"]
mod g2_boundary_params;
#[path = "midi_effect_tests.rs"]
mod midi_effects;
#[path = "p14_engine_tests.rs"]
mod p14;
#[path = "p17_engine_tests.rs"]
mod p17;
#[path = "p18_engine_tests.rs"]
mod p18;
#[path = "p19_engine_tests.rs"]
pub(crate) mod p19;
#[path = "p20_engine_tests.rs"]
mod p20;
#[path = "p21_engine_tests.rs"]
mod p21;
#[path = "p4_engine_tests.rs"]
mod p4;
#[path = "p9_engine_tests.rs"]
mod p9;
#[path = "preset_engine_tests.rs"]
mod presets;

/// The helper and the test plugin as cargo built them, or `None` when the
/// helper is missing.
pub(crate) fn fixtures() -> Option<(PathBuf, PathBuf)> {
    let helper = crate::paths::km_host();
    if !helper.exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "{} is missing; CI builds it before the tests",
            helper.display()
        );
        eprintln!(
            "skipped: {} is missing; run `cargo build -p km-host`",
            helper.display()
        );
        return None;
    }
    let exe = std::env::current_exe().expect("test executable path");
    let plugin = exe.with_file_name("libkm_test_plugin.so");
    assert!(plugin.exists(), "{} is missing", plugin.display());
    Some((helper, plugin))
}

pub(super) fn sine_entry(path: PathBuf) -> Entry {
    Entry {
        key: SINE.into(),
        format: Format::Clap,
        path,
        desc: PluginDesc {
            id: "kapellmeister.test.sine".into(),
            name: "KM Test Sine".into(),
            is_instrument: true,
            ..PluginDesc::default()
        },
    }
}

pub(super) const OCTAVE: &str = "clap:kapellmeister.test.octave";

pub(super) fn octave_entry(path: PathBuf) -> Entry {
    Entry {
        key: OCTAVE.into(),
        format: Format::Clap,
        path,
        desc: PluginDesc {
            id: "kapellmeister.test.octave".into(),
            name: "KM Test Octave".into(),
            is_midi_effect: true,
            ..PluginDesc::default()
        },
    }
}

pub(super) fn plain_entry(path: PathBuf) -> Entry {
    Entry {
        key: PLAIN.into(),
        format: Format::Clap,
        path,
        desc: PluginDesc {
            id: "kapellmeister.test.plain".into(),
            name: "KM Test Plain".into(),
            ..PluginDesc::default()
        },
    }
}

pub(super) fn delay_entry(path: PathBuf) -> Entry {
    Entry {
        key: DELAY.into(),
        format: Format::Clap,
        path,
        desc: PluginDesc {
            id: "kapellmeister.test.delay".into(),
            name: "KM Test Delay".into(),
            ..PluginDesc::default()
        },
    }
}

/// The test plugin's state: gain, then octave, as little-endian `f64`s.
pub(super) fn sine_state(gain: f64, octave: f64) -> Vec<u8> {
    [gain.to_le_bytes(), octave.to_le_bytes()].concat()
}

/// A conductor, a supervisor and an engine, with the test plugin on
/// track 0 playing `notes` in a one-bar loop.
pub(super) struct Rig {
    pub(super) handle: Handle,
    /// The plugins the supervisor and the conductor know.
    pub(super) registry: Registry,
    engine: Engine,
    pub(super) supervisor: Supervisor,
    frames: usize,
    /// Frames since the song started.
    song: usize,
    _midi: rtrb::Consumer<crate::clock::Timed>,
}

/// A bar at 120 BPM and 48 kHz, in frames.
const BAR: usize = 4 * 960 * SAMPLES_PER_TICK;

impl Rig {
    /// The test plugin's instrument (its effect known as well), or `None`
    /// when the helper is missing.
    fn start(frames: usize, deadline: f64, notes: Vec<NoteSpec>) -> Option<Rig> {
        let (helper, plugin) = fixtures()?;
        let entries = vec![
            sine_entry(plugin.clone()),
            delay_entry(plugin.clone()),
            plain_entry(plugin),
        ];
        Some(Rig::with(helper, entries, frames, deadline, notes))
    }

    /// The first of `entries` as the instrument.
    fn with(
        helper: PathBuf,
        entries: Vec<Entry>,
        frames: usize,
        deadline: f64,
        notes: Vec<NoteSpec>,
    ) -> Rig {
        Rig::make(helper, entries, frames, deadline, notes, false, None)
    }

    /// [`Rig::with`], the engine starting every chain of a kind before it
    /// waits for any (`parallel`), and playing the browser's previews from
    /// `previews`.
    pub(super) fn make(
        helper: PathBuf,
        entries: Vec<Entry>,
        frames: usize,
        deadline: f64,
        notes: Vec<NoteSpec>,
        parallel: bool,
        previews: Option<crate::engine::preview::Player>,
    ) -> Rig {
        let key = entries[0].key.clone();
        let registry = Registry::with(entries);
        let (handle, ports, _) =
            conductor::spawn_with_registry(Session::default(), registry.clone());
        let (plans, plan_ports) = plan_rings();
        let (midi, midi_rx) = rtrb::RingBuffer::new(4096);
        let engine = Engine::new(
            f64::from(RATE),
            ports,
            handle.shared().clone(),
            plan_ports,
            midi,
        )
        .with_deadline(deadline)
        .with_parallel_chains(parallel);
        let engine = match previews {
            Some(player) => engine.with_previews(player),
            None => engine,
        };
        let config = Config {
            helper,
            sample_rate: RATE,
            cpu: None,
            cores: Vec::new(),
        };
        let (supervisor, _) = supervisor::spawn(config, handle.clone(), registry.clone(), plans);
        let mut rig = Rig {
            registry,
            handle,
            engine,
            supervisor,
            frames,
            song: 0,
            _midi: midi_rx,
        };
        rig.submit(vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TRACK,
                plugin: Some(key),
            },
            Command::AddClip {
                track: TRACK,
                name: None,
                bars: Some(1),
                notes: Some(notes),
                launch: Some(true),
            },
        ]);
        rig.wait_for("the instrument to run", |s| {
            s.first().is_some_and(|i| i.state == SlotState::Running)
        });
        // One block more, so the engine holds the plan with the chain.
        rig.run(1);
        rig
    }

    pub(super) fn submit(&self, cmds: Vec<Command>) -> conductor::Done {
        let tx = Transaction {
            author: Author::User,
            label: "test".into(),
            at: At::Now,
            cmds,
        };
        let done = self.handle.submit(tx).recv_timeout(Duration::from_secs(5));
        done.expect("the conductor answers")
            .expect("the commands apply")
    }

    /// Run `blocks` blocks and return the left channel.
    pub(super) fn run(&mut self, blocks: usize) -> Vec<f32> {
        let mut out = vec![0.0; self.frames * 2];
        let mut left = Vec::with_capacity(blocks * self.frames);
        for _ in 0..blocks {
            self.engine.process(&mut out, 2, Duration::ZERO);
            left.extend(out.as_chunks::<2>().0.iter().map(|[l, _]| *l));
        }
        self.song += blocks * self.frames;
        left
    }

    /// Run on to bar `n` (counted from 0) and return its left channel.
    fn bar(&mut self, n: usize) -> Vec<f32> {
        assert!(self.song <= n * BAR, "bar {n} has begun");
        self.run((n * BAR - self.song) / self.frames);
        assert_eq!(self.song, n * BAR, "bars start on a block");
        self.run(BAR / self.frames)
    }

    /// Wait until the supervisor has sent the engine a plan for the
    /// project as it is now, and run the block that takes it.  (It answers
    /// a question only after sending one; the question is about a plugin
    /// that does not exist.)
    fn sync(&mut self) {
        let nobody = supervisor::SlotKey::Insert {
            insert: InsertId(u32::MAX),
        };
        assert!(self.supervisor.slot_reload(nobody).is_err());
        self.run(1);
    }

    /// Start playing; returns the left channel from the song's first frame.
    fn play(&mut self, blocks: usize) -> Vec<f32> {
        self.play_with(Command::Play, blocks)
    }

    fn play_with(&mut self, command: Command, blocks: usize) -> Vec<f32> {
        self.submit(vec![command]);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            // The block that took the Play message starts the song.
            let first = self.run(1);
            if self.handle.clock().0 {
                self.song = self.frames;
                let mut left = first;
                left.extend(self.run(blocks - 1));
                return left;
            }
            assert!(Instant::now() < until, "the engine never started playing");
        }
    }

    /// Keep the engine running until the supervisor's status satisfies
    /// `ok`.
    fn wait_for(&mut self, what: &str, ok: impl Fn(&[StripInfo]) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        while !ok(&self.supervisor.status()) {
            assert!(
                Instant::now() < until,
                "timed out waiting for {what}: {:?}",
                self.supervisor.status()
            );
            self.run(1);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn strip(&self) -> StripInfo {
        self.supervisor.status()[0].clone()
    }
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

fn signal(pid: u32, signal: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_raw(pid as i32).expect("a helper pid");
    rustix::process::kill_process(pid, signal).expect("the helper takes the signal");
}

/// An A4 a sixteenth into the bar, at full velocity.
fn a4_on_the_second_sixteenth() -> Vec<NoteSpec> {
    vec![NoteSpec {
        start: 240,
        len: 960,
        pitch: 69,
        vel: Some(127),
        prob: None,
        ratchet: None,
        cond: None,
    }]
}

/// A4 held through the whole bar, so the loop retriggers it every bar.
fn a4_all_bar() -> Vec<NoteSpec> {
    vec![NoteSpec {
        start: 0,
        len: 3_840,
        pitch: 69,
        vel: Some(127),
        prob: None,
        ratchet: None,
        cond: None,
    }]
}

#[test]
fn a_note_starts_on_its_exact_frame_at_64_128_and_256_frames() {
    for frames in [64, 128, 256] {
        let Some(mut rig) = Rig::start(frames, 50.0, a4_on_the_second_sixteenth()) else {
            return;
        };
        let blocks = (240 * SAMPLES_PER_TICK + 4_000).div_ceil(frames);
        let left = rig.play(blocks);
        let first = left
            .iter()
            .position(|s| *s != 0.0)
            .expect("the note sounds");
        let expected = 240 * SAMPLES_PER_TICK + LIMITER_DELAY;
        assert_eq!(first, expected, "{frames} frames");
        // Gain 0.5 at full velocity, 440 Hz from phase 0.
        for (n, sample) in left[first..first + 400].iter().enumerate() {
            let want = 0.5 * (std::f64::consts::TAU * 440.0 * n as f64 / f64::from(RATE)).cos();
            assert!(
                (f64::from(*sample) - want).abs() < 1e-4,
                "{frames} frames, sample {n}: {sample} against {want}"
            );
        }
    }
}

#[test]
fn a_state_survives_a_crash_and_a_reload() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let state = sine_state(0.25, 0.0);
    rig.supervisor.set_state(TRACK, state.clone()).unwrap();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), state);
    let bar = BAR;
    let before = rig.play(bar / 128 + 1);
    assert!(
        (peak(&before) - 0.25).abs() < 1e-3,
        "peak {}",
        peak(&before)
    );

    signal(rig.strip().pid.unwrap(), rustix::process::Signal::KILL);
    rig.wait_for("the crash to be seen", |s| s[0].state == SlotState::Crashed);
    assert_eq!(rig.strip().message.as_deref(), Some("crashed"));
    rig.run(4);
    assert_eq!(peak(&rig.run(bar / 128)), 0.0, "a crashed track is silent");

    rig.supervisor.reload(TRACK).unwrap();
    assert_eq!(rig.strip().state, SlotState::Running);
    rig.run(4);
    // The loop's next bar retriggers the note, at the restored gain.
    let after = rig.run(bar / 128 + 1);
    assert!((peak(&after) - 0.25).abs() < 1e-3, "peak {}", peak(&after));
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), state);
}

#[test]
fn a_stuck_helper_is_stopped_and_its_track_goes_silent() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let bar = BAR;
    assert!(peak(&rig.play(bar / 128)) > 0.4);
    let pid = rig.strip().pid.unwrap();
    // Give the single attack the offline allowance, then exercise the live deadline.
    rig.engine = rig.engine.with_deadline(crate::engine::DEADLINE);
    signal(pid, rustix::process::Signal::STOP);
    let stopped = Instant::now();
    rig.wait_for("the stuck helper to be stopped", |s| {
        s[0].state == SlotState::Crashed
    });
    assert!(stopped.elapsed() >= supervisor::STUCK);
    assert_eq!(
        rig.strip().message.as_deref(),
        Some("stopped responding and was stopped")
    );
    rig.run(4);
    assert_eq!(peak(&rig.run(bar / 128)), 0.0);
    let process = std::path::PathBuf::from(format!("/proc/{pid}"));
    super::wait_until("the helper to be reaped", Duration::from_secs(5), || {
        !process.try_exists().unwrap()
    });
}

#[test]
fn removing_and_restoring_an_instrument_keeps_its_sound() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let state = sine_state(0.75, -1.0);
    rig.supervisor.set_state(TRACK, state.clone()).unwrap();
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    rig.wait_for("the instrument to go", |s| s.is_empty());
    let undone = rig.handle.undo().recv_timeout(Duration::from_secs(2));
    assert!(matches!(undone, Ok(Some(_))), "{undone:?}");
    rig.wait_for("the instrument to return", |s| {
        s.first().is_some_and(|i| i.state == SlotState::Running)
    });
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), state);
}

#[test]
fn the_conductor_refuses_plugins_the_registry_lacks() {
    let (handle, _ports, _) = conductor::spawn(Session::default(), Box::new(|key| key == SINE));
    let tx = |plugin: &str| Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TRACK,
                plugin: Some(plugin.into()),
            },
        ],
    };
    let wait = Duration::from_secs(2);
    let refused = handle
        .submit(tx("clap:not.here"))
        .recv_timeout(wait)
        .unwrap();
    assert!(
        matches!(&refused, Err(crate::command::Refusal::Invalid(m)) if m.contains("clap:not.here")),
        "{refused:?}"
    );
    assert!(
        handle.view().session.project.tracks.is_empty(),
        "nothing applied"
    );
    handle.submit(tx(SINE)).recv_timeout(wait).unwrap().unwrap();
}

fn track(id: u32, name: &str) -> crate::model::Track {
    let role = crate::model::Role::default();
    let mut track = crate::model::Track::new(TrackId(id), name.into(), role);
    track.instrument = Some(crate::model::Instrument::new(SINE.into()));
    track
}

/// A chain on `strip` running `stages` (insert, latency).
fn running(strip: StripRef, stages: &[(Option<InsertId>, u32)]) -> Running {
    Running {
        strip,
        chain: std::sync::Arc::new(Chain::create().unwrap().0),
        status: std::sync::Arc::new(StripStatus::default()),
        stages: stages
            .iter()
            .enumerate()
            .map(|(slot, &(insert, latency))| RunningStage {
                helper_instance: slot as u64,
                insert,
                slot,
                latency,
                key_channels: 0,
                parameters: Default::default(),
            })
            .collect(),
    }
}

fn on_track(id: u32) -> StripRef {
    StripRef::Track { track: TrackId(id) }
}

#[test]
fn the_mix_plan_follows_the_project_track_order() {
    let mut project = crate::model::Project::default();
    for (id, name) in [(2, "Bass"), (0, "Lead")] {
        project.tracks.push(std::sync::Arc::new(track(id, name)));
    }
    let instrument = [(None, 0)];
    // Track 7 left the project; its chain is not mixed.
    let chains = [
        running(on_track(0), &instrument),
        running(on_track(7), &instrument),
        running(on_track(2), &instrument),
    ];
    let plan = supervisor::mix_plan(&project, &chains, &Default::default(), &Default::default());
    let order: Vec<TrackId> = plan.strips.iter().map(|s| s.track).collect();
    assert_eq!(order, [TrackId(2), TrackId(0)]);
    assert!(
        plan.strips
            .iter()
            .all(|s| s.gains == [1.0; 2] && s.chain.as_ref().unwrap().stages.len() == 1)
    );
    let bass = &mut std::sync::Arc::make_mut(&mut project.tracks[0]).mix;
    bass.solo = true;
    bass.gain = 0.5;
    bass.pan = 1.0;
    let plan = supervisor::mix_plan(&project, &chains, &Default::default(), &Default::default());
    assert_eq!(plan.strips[0].gains, [0.0, 0.5]);
    assert_eq!(plan.strips[1].gains, [0.0; 2]);
}

#[test]
fn every_path_in_the_mix_plan_is_as_late_as_the_latest() {
    use crate::model::{Bus, BusId, Insert, Send};
    let insert = |id, bypass| Insert {
        allocation: Default::default(),
        knob_players: Default::default(),
        midi_effect: false,
        sidechain: None,
        id: InsertId(id),
        plugin: "clap:kapellmeister.test.delay".into(),
        params: Default::default(),
        bypass,
    };
    let mut project = crate::model::Project::default();
    let dry = track(0, "Dry");
    let mut wet = track(1, "Wet");
    wet.inserts = vec![insert(10, false), insert(11, true)];
    wet.sends = vec![Send::new(BusId(20), 0.5)];
    project.tracks = vec![std::sync::Arc::new(dry), std::sync::Arc::new(wet)];
    project.buses = vec![std::sync::Arc::new(Bus {
        id: BusId(20),
        allocation: Default::default(),
        name: "Echo".into(),
        inserts: vec![insert(21, false)],
        mix: Default::default(),
    })];
    project.master.inserts = vec![insert(30, false)];
    let chains = [
        running(on_track(0), &[(None, 0)]),
        // The bypassed insert would add 1000 frames.
        running(
            on_track(1),
            &[
                (None, 10),
                (Some(InsertId(10)), 100),
                (Some(InsertId(11)), 1000),
            ],
        ),
        running(
            StripRef::Bus { bus: BusId(20) },
            &[(Some(InsertId(21)), 50)],
        ),
        running(StripRef::Master, &[(Some(InsertId(30)), 7)]),
    ];
    let plan = supervisor::mix_plan(&project, &chains, &Default::default(), &Default::default());
    let delays: Vec<(usize, usize)> = plan
        .strips
        .iter()
        .map(|s| (s.delay.near, s.delay.far))
        .collect();
    // Tracks wait for the latest track (110) to the sends, and for the bus
    // (50) as well to the master.
    assert_eq!(delays, [(110, 160), (0, 50)]);
    let stages = &plan.strips[1].chain.as_ref().unwrap().stages;
    assert_eq!(stages.len(), 2, "bypassed: left out");
    assert_eq!(plan.strips[1].post_sends, [(0, 0.5)]);
    assert_eq!((plan.buses[0].delay.near, plan.buses[0].delay.far), (0, 0));
    assert!(plan.master.chain.is_some());
    assert_eq!(plan.latency, 110 + 50 + 7);
    std::sync::Arc::make_mut(&mut project.tracks[0]).mix.solo = true;
    std::sync::Arc::make_mut(&mut project.tracks[1]).sends[0].tap = crate::model::SendTap::Pre;
    let plan = supervisor::mix_plan(&project, &chains, &Default::default(), &Default::default());
    assert!(!plan.strips[1].audible, "another track is soloed");
    assert_eq!(plan.strips[1].pre_sends, [(0, 0.5)]);
}

fn found(path: &str, mtime: u64) -> Found {
    Found {
        format: Format::Clap,
        path: path.into(),
        mtime,
    }
}

#[test]
fn a_scan_covers_only_new_and_changed_files_and_blocks_until_a_change() {
    let desc = PluginDesc {
        id: "a".into(),
        name: "A".into(),
        ..PluginDesc::default()
    };
    let cache = Cache {
        files: vec![
            Scanned {
                file: found("/p/a.clap", 1),
                plugins: vec![desc.clone()],
            },
            Scanned {
                file: found("/p/b.clap", 1),
                plugins: vec![],
            },
        ],
        blocked: vec![
            Blocked {
                file: found("/p/bad.clap", 1),
                reason: "crashed".into(),
            },
            Blocked {
                file: found("/p/fixed.clap", 1),
                reason: "crashed".into(),
            },
        ],
    };
    // b.clap changed, c.clap is new, fixed.clap changed, gone.clap vanished.
    let now = [
        found("/p/a.clap", 1),
        found("/p/b.clap", 2),
        found("/p/bad.clap", 1),
        found("/p/c.clap", 5),
        found("/p/fixed.clap", 3),
    ];
    let (keep, scan) = registry::plan(&cache, &now);
    assert_eq!(keep.files.len(), 1);
    assert_eq!(keep.files[0].file, found("/p/a.clap", 1));
    assert_eq!(keep.blocked.len(), 1);
    assert_eq!(keep.blocked[0].file, found("/p/bad.clap", 1));
    assert_eq!(
        scan,
        [
            found("/p/b.clap", 2),
            found("/p/c.clap", 5),
            found("/p/fixed.clap", 3)
        ]
    );
}

#[test]
fn registry_entries_are_keyed_by_format_and_id_and_sorted_by_name() {
    let plugin = |id: &str, name: &str| PluginDesc {
        id: id.into(),
        name: name.into(),
        ..PluginDesc::default()
    };
    let cache = Cache {
        files: vec![
            Scanned {
                file: found("/p/two.clap", 1),
                plugins: vec![plugin("z.synth", "Zeta"), plugin("a.synth", "Alpha")],
            },
            Scanned {
                file: Found {
                    format: Format::Vst3,
                    path: "/p/a.vst3".into(),
                    mtime: 1,
                },
                plugins: vec![plugin("0123ABCD", "Alpha")],
            },
            // The same CLAP id found twice: listed once.
            Scanned {
                file: found("/q/two.clap", 1),
                plugins: vec![plugin("z.synth", "Zeta")],
            },
        ],
        blocked: Vec::new(),
    };
    let keys: Vec<String> = registry::entries(&cache)
        .into_iter()
        .map(|e| e.key)
        .collect();
    assert_eq!(keys, ["clap:a.synth", "vst3:0123ABCD", "clap:z.synth"]);
}

#[test]
fn plugins_are_looked_for_in_the_home_system_and_listed_folders() {
    let dirs = registry::search_dirs(std::path::Path::new("/home/u"), |var| {
        (var == "LV2_PATH").then(|| "/opt/lv2::/more/lv2".to_string())
    });
    let lv2: Vec<&std::path::Path> = dirs
        .iter()
        .filter(|(f, _)| *f == Format::Lv2)
        .map(|(_, p)| p.as_path())
        .collect();
    assert_eq!(
        lv2,
        [
            "/home/u/.lv2",
            "/usr/lib/lv2",
            "/usr/local/lib/lv2",
            "/opt/lv2",
            "/more/lv2"
        ]
        .map(std::path::Path::new)
    );
    assert!(dirs.contains(&(Format::Clap, "/home/u/.clap".into())));
    assert!(dirs.contains(&(Format::Vst3, "/usr/lib/vst3".into())));
}

#[test]
fn the_audio_core_is_a_performance_core_past_the_first_two() {
    assert_eq!(parse_cpu_list("0-3,8,10-11\n"), [0, 1, 2, 3, 8, 10, 11]);
    assert_eq!(parse_cpu_list(""), Vec::<usize>::new());
    let all: Vec<usize> = (0..28).collect();
    let performance: Vec<usize> = (0..16).collect();
    assert_eq!(pick_cpu(&all, Some(&performance)), Some(2));
    assert_eq!(pick_cpu(&all, None), Some(2));
    // Only efficiency cores allowed: one of them.
    assert_eq!(pick_cpu(&[20, 21], Some(&performance)), Some(20));
    assert_eq!(pick_cpu(&[0, 1], None), Some(0));
    assert_eq!(pick_cpu(&[], None), None);
}

#[test]
fn a_device_is_named_by_its_id_with_or_without_the_host_or_by_its_name() {
    let card = DeviceInfo {
        id: "alsa:hw:CARD=PCH,DEV=0".into(),
        name: "HDA Intel PCH".into(),
    };
    for wanted in [
        "alsa:hw:CARD=PCH,DEV=0",
        "hw:CARD=PCH,DEV=0",
        "HDA Intel PCH",
    ] {
        assert!(names_device(&card, wanted), "{wanted}");
    }
    for wanted in ["hw:CARD=PCH", "alsa", "default"] {
        assert!(!names_device(&card, wanted), "{wanted}");
    }
}

/// The test plugin on track 0 of a rig, or `None` when the helper is
/// missing: a real plugin for tests of what agents do with one.
pub(super) fn sine_rig() -> Option<Rig> {
    Rig::start(128, 50.0, a4_all_bar())
}

/// This machine's Surge XT (CLAP) on track 0 of a rig, and its key: what
/// an agent has to make sense of.
pub(super) fn surge_xt_rig() -> (String, Rig) {
    let (helper, _) = fixtures().expect("the helper is built");
    let data = std::env::temp_dir().join(format!("km-surge-rig-{}", std::process::id()));
    let entries = registry::refresh(&helper, &data).expect("the helper lists its formats");
    let _ = std::fs::remove_dir_all(&data);
    let surge = entries
        .into_iter()
        .find(|e| e.desc.name == "Surge XT" && e.format == Format::Clap)
        .expect("Surge XT CLAP is installed");
    let key = surge.key.clone();
    (key, Rig::with(helper, vec![surge], 128, 50.0, a4_all_bar()))
}

/// Its parameters, as the helper reports them.
pub(super) fn surge_xt_parameters() -> (String, Vec<km_ipc::wire::ParamInfo>) {
    let (key, rig) = surge_xt_rig();
    (key, rig.supervisor.params(TRACK).expect("parameters"))
}

#[test]
#[ignore = "needs Surge XT in ~/.clap, ~/.vst3 or ~/.lv2"]
fn surge_xt_plays_a4_through_the_engine() {
    let (helper, _) = fixtures().expect("the helper is built");
    // A scan of this machine's plugins, cached in a folder of its own.
    let data = std::env::temp_dir().join(format!("km-engine-test-{}", std::process::id()));
    let entries = registry::refresh(&helper, &data).expect("the helper lists its formats");
    let _ = std::fs::remove_dir_all(&data);
    let surge: Vec<Entry> = entries
        .into_iter()
        .filter(|e| e.desc.name == "Surge XT")
        .collect();
    assert!(
        surge.iter().any(|e| e.format == Format::Clap),
        "Surge XT CLAP is scanned: {surge:?}"
    );
    let bar = BAR;
    for entry in surge {
        let key = entry.key.clone();
        let mut rig = Rig::with(helper.clone(), vec![entry], 128, 50.0, a4_all_bar());
        let params = rig.supervisor.params(TRACK).expect("parameters");
        let left = rig.play(bar / 128);
        // Past the attack, before the note ends.
        let tone = &left[bar / 2..bar / 2 + 8_192];
        let level = peak(tone);
        let (hz, _) = crate::audio::analysis::detect_pitch_hz(tone, RATE as f32)
            .unwrap_or_else(|| panic!("{key}: no pitch"));
        eprintln!(
            "{key}: {} parameters, peak {level:.3}, {hz:.1} Hz",
            params.len()
        );
        assert!(params.len() > 100, "{key}: {} parameters", params.len());
        assert!((0.05..0.9).contains(&level), "{key}: peak {level}");
        assert!((436.0..444.0).contains(&hz), "{key}: {hz} Hz");
    }
}

#[test]
fn modulation_of_instrument_and_insert_is_audible_on_their_own_sample_frames() {
    use crate::command::Created;
    use crate::model::modulation::{Envelope, Shape};
    use crate::model::{ModTarget, Modulator};
    let lead = NoteSpec {
        start: 5,
        len: 100,
        ..a4_all_bar()[0]
    };
    let Some(mut rig) = Rig::start(128, 50.0, vec![lead]) else {
        return;
    };
    let done = rig.submit(vec![Command::AddInsert {
        strip: StripRef::Track { track: TRACK },
        plugin: DELAY.into(),
        at: None,
    }]);
    let [Created::Insert(delay)] = done.created[..] else {
        panic!("missing insert")
    };
    rig.wait_for("delay parameter bank", |s| {
        s.iter().filter(|i| i.state == SlotState::Running).count() == 2
    });
    rig.sync();
    let step = Modulator {
        shape: Shape::Step,
        period_ticks: 10,
        min: 0.2,
        max: 0.4,
        steps: vec![0.0, 1.0],
        ..Modulator::default()
    };
    let envelope = Modulator {
        shape: Shape::Envelope,
        envelope: Envelope {
            attack_ticks: 20,
            decay_ticks: 0,
            sustain: 1.,
            release_ticks: 8,
        },
        ..Modulator::default()
    };
    rig.submit(vec![
        Command::SetModulator {
            track: TRACK,
            target: ModTarget::Param {
                insert: None,
                id: 1,
            },
            modulator: Some(step),
        },
        Command::SetModulator {
            track: TRACK,
            target: ModTarget::Param {
                insert: Some(delay),
                id: 1,
            },
            modulator: Some(envelope),
        },
    ]);
    rig.sync();
    let left = rig.play(24);
    let onset = 5 * SAMPLES_PER_TICK;
    for i in 0..2200 {
        let source = onset + i;
        let after_delay = source + 100;
        let gain = if (source / (10 * SAMPLES_PER_TICK)).is_multiple_of(2) {
            0.2
        } else {
            0.4
        };
        let envelope_tick = if after_delay >= 25 * SAMPLES_PER_TICK {
            25.
        } else {
            (after_delay / (4 * SAMPLES_PER_TICK) * 4) as f64
        };
        let gate = ((envelope_tick - 5.) / 20.).clamp(0., 1.);
        let want = (std::f64::consts::TAU * 440. * i as f64 / f64::from(RATE)).cos() * gain * gate;
        let got = left[after_delay + LIMITER_DELAY];
        assert!(
            (f64::from(got) - want).abs() < 2e-5,
            "sample {i}, got {got}, wanted {want}"
        );
    }
}

#[test]
fn a_sound_servers_bridge_gets_256_frames_and_a_card_128() {
    use crate::engine::device::{AudioSettings, DeviceInfo, default_frames};
    let device = |id: &str, name: &str| DeviceInfo {
        id: id.into(),
        name: name.into(),
    };
    for bridge in [
        device("alsa:pulse", "PulseAudio Sound Server"),
        device("alsa:pipewire", "PipeWire Sound Server"),
        device(
            "alsa:default",
            "Playback/recording through the PulseAudio sound server",
        ),
        device(
            "alsa:default",
            "Default ALSA Output (currently PipeWire Media Server)",
        ),
    ] {
        assert_eq!(default_frames(&bridge), 256, "{bridge:?}");
    }
    for card in [
        device("alsa:hw:CARD=PCH,DEV=0", "HDA Intel PCH, ALC289 Analog"),
        device("alsa:default", "Default Audio Device"),
    ] {
        assert_eq!(default_frames(&card), 128, "{card:?}");
    }
    // A saved setting still decides; without one the device does.
    let saved: AudioSettings = serde_json::from_str(r#"{"frames": 128}"#).unwrap();
    assert_eq!(saved.frames, Some(128));
    let unset: AudioSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(unset.frames, None);
}

#[test]
fn a_burst_of_one_stream_error_is_logged_once_with_its_count() {
    use std::time::{Duration, Instant};

    use crate::engine::device::Burst;

    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let eio = "ALSA function 'snd_pcm_avail_delay' failed with error 'I/O error (5)'";
    let mut burst = Burst::default();
    assert_eq!(burst.error("underrun".into(), at(0)), ["underrun"]);
    // Another error: the underrun came once, so nothing more to say of it.
    assert_eq!(burst.error(eio.into(), at(1)), [eio]);
    for i in 0..1183 {
        assert!(burst.error(eio.into(), at(1 + i / 40)).is_empty());
    }
    let last = at(1 + 1182 / 40);
    assert_eq!(burst.ends(), Some(last + Duration::from_secs(1)));
    assert_eq!(burst.close(), Some(format!("{eio} (1183 more times)")));
    assert_eq!(burst.close(), None);
    assert_eq!(burst.ends(), None);
    // More than a second apart, the same error is news again.
    assert_eq!(burst.error("underrun".into(), at(5_000)), ["underrun"]);
    assert_eq!(burst.error("underrun".into(), at(6_500)), ["underrun"]);
    // Another error ends a burst, saying first how many more came.
    assert!(burst.error("underrun".into(), at(6_600)).is_empty());
    assert_eq!(
        burst.error(eio.into(), at(6_700)),
        ["underrun (once more)", eio]
    );
}

#[test]
fn only_the_stream_whose_turn_it_is_renders_and_a_block_in_hand_finishes() {
    use crate::engine::device::Slot;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counted(Vec<u32>, Arc<AtomicUsize>);
    impl Drop for Counted {
        fn drop(&mut self) {
            self.1.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let slot = Slot::new(Counted(Vec::new(), dropped.clone()), 0);
    {
        let mut engine = slot.borrow(0).expect("stream 0's turn");
        engine.0.push(0);
        // Handed to stream 1 while stream 0 renders a block: stream 1 has
        // it once that block is done.
        slot.hand_to(1);
        assert!(slot.borrow(1).is_none());
    }
    assert!(slot.borrow(0).is_none(), "stream 0's turn has passed");
    slot.borrow(1).expect("stream 1's turn").0.push(1);
    drop(slot);
    assert_eq!(dropped.load(Ordering::SeqCst), 1, "the engine went once");

    let slot = Slot::new(Counted(Vec::new(), dropped.clone()), 0);
    let engine = slot.take().expect("no stream has it");
    assert!(slot.borrow(0).is_none() && slot.take().is_none());
    drop(slot);
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "taken, it is the caller's"
    );
    drop(engine);
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
}

#[test]
fn a_device_takes_the_engine_over_only_at_its_rate_its_own_channels_first() {
    use crate::engine::device::offered_at;
    use cpal::{SampleFormat, SupportedBufferSize, SupportedStreamConfigRange};
    let buffers = |min, max| SupportedBufferSize::Range { min, max };
    let range = |channels, min, max, format, buffer| {
        SupportedStreamConfigRange::new(channels, min, max, buffer, format)
    };
    let cd_only = [range(
        2,
        44_100,
        44_100,
        SampleFormat::F32,
        buffers(64, 4096),
    )];
    assert_eq!(offered_at(&cd_only, 48_000, 2), None);
    let card = [
        range(6, 8_000, 192_000, SampleFormat::F32, buffers(64, 4096)),
        range(2, 8_000, 192_000, SampleFormat::F32, buffers(32, 2048)),
        range(2, 8_000, 192_000, SampleFormat::I16, buffers(16, 1024)),
    ];
    assert_eq!(offered_at(&card, 48_000, 2), Some((2, buffers(32, 2048))));
    assert_eq!(offered_at(&card, 48_000, 6), Some((6, buffers(64, 4096))));
    let mixed = [card[0], card[2]];
    assert_eq!(offered_at(&mixed, 48_000, 2), Some((6, buffers(64, 4096))));
    assert_eq!(offered_at(&mixed[1..], 48_000, 2), None);
}

#[test]
fn keeping_an_audio_device_leaves_the_other_settings_and_a_foreign_file_alone() {
    use crate::engine::device::{Audio, AudioSettings, load_settings};
    let dir = std::env::temp_dir().join(format!("km-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("settings.json");
    std::fs::write(
        &file,
        r#"{"audio_cpu": 3, "parallel_chains": true, "frames": 128}"#,
    )
    .unwrap();
    let audio = Audio::default();
    audio
        .switch(Some("alsa:hw:CARD=USB,DEV=0"), None, &dir)
        .unwrap();
    let kept = AudioSettings {
        audio_device: Some("alsa:hw:CARD=USB,DEV=0".into()),
        frames: None,
        audio_cpu: Some(3),
        parallel_chains: true,
        ..Default::default()
    };
    assert_eq!(load_settings(&dir), kept);

    std::fs::write(&file, "[1, 2]").unwrap();
    assert!(audio.switch(None, Some(256), &dir).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "[1, 2]");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_frame_count_the_app_would_refuse_at_start_is_not_kept() {
    use crate::engine::device::{Audio, FRAMES};
    let dir = std::env::temp_dir().join(format!("km-frames-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let too_many = FRAMES.end() + 1;
    let refused = Audio::default().switch(None, Some(too_many), &dir);
    let why = format!("frames must be 16 to 2048, not {too_many}");
    assert_eq!(refused, Err(why));
    assert!(!dir.join("settings.json").exists());
}

#[test]
fn a_preview_plays_out_gives_way_to_the_next_and_stops() {
    use crate::engine::preview::{self, Player};
    let (previews, mut player) = preview::rings();
    let mix = |player: &mut Player, frames: usize| {
        let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
        player.take_cues();
        player.mix(&mut left, &mut right);
        left
    };
    previews.play(vec![[0.5, -0.5]; 3]).unwrap();
    assert_eq!(mix(&mut player, 2), [0.5, 0.5]);
    assert_eq!(mix(&mut player, 2), [0.5, 0.0], "played out");
    assert_eq!(mix(&mut player, 2), [0.0, 0.0]);
    previews.play(vec![[0.25, 0.25]; 4]).unwrap();
    assert_eq!(mix(&mut player, 1), [0.25]);
    previews.play(vec![[1.0, 1.0]; 4]).unwrap();
    assert_eq!(
        mix(&mut player, 1),
        [1.0],
        "the next one plays from its start"
    );
    previews.stop().unwrap();
    assert_eq!(mix(&mut player, 1), [0.0]);
}

/// The test instrument plays A4 at gain 0.5 on a track while the browser
/// plays a steady 0.25: the output carries both, the track only its own.
#[test]
fn a_preview_sounds_on_the_output_and_on_no_track() {
    use crate::engine::preview;
    use crate::engine::supervisor::ListenPoint;
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let (previews, player) = preview::rings();
    let entries = vec![sine_entry(plugin)];
    let mut rig = Rig::make(
        helper,
        entries,
        128,
        50.0,
        a4_all_bar(),
        false,
        Some(player),
    );
    let track = ListenPoint::Track(TRACK);
    let loudest = |frames: &[[f32; 2]]| {
        let each = frames.iter().map(|[l, r]| l.abs().max(r.abs()));
        each.fold(0.0f32, f32::max)
    };
    // A track's ring starts with the first listen and fills once a plan
    // carries it.
    rig.supervisor.listen(track, 0.1).unwrap();
    rig.play(8);
    let until = Instant::now() + Duration::from_secs(10);
    while loudest(&rig.supervisor.listen(track, 0.1).unwrap().frames) < 0.4 {
        assert!(Instant::now() < until, "the track's ring stays empty");
        rig.run(8);
    }
    previews.play(vec![[0.25, 0.25]; 48_000]).unwrap();
    let heard = rig.run(100);
    assert!(
        (peak(&heard) - 0.75).abs() < 0.01,
        "output {}",
        peak(&heard)
    );
    let on_track = loudest(&rig.supervisor.listen(track, 0.2).unwrap().frames);
    assert!((on_track - 0.5).abs() < 0.01, "track {on_track}");
    previews.stop().unwrap();
    // On past what the limiter holds back.
    rig.run(20);
    let after = rig.run(100);
    assert!(
        (peak(&after) - 0.5).abs() < 0.01,
        "after the stop {}",
        peak(&after)
    );
}

#[test]
fn stale_device_window_requests_cannot_reach_a_replacement_slot() {
    let Some(rig) = Rig::start(128, 1.0, vec![]) else {
        return;
    };
    let epoch = rig.handle.view().epoch();
    let instrument = rig
        .supervisor
        .status()
        .iter()
        .find(|i| i.slot == supervisor::SlotKey::Instrument { track: TrackId(0) })
        .cloned()
        .unwrap();
    rig.supervisor
        .slot_editor_for(instrument.clone(), epoch, false)
        .unwrap();
    let session = rig.handle.view().session.clone();
    let new_epoch = rig
        .handle
        .open(session, vec![], Author::User, "Replace project")
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_ne!(new_epoch, epoch);
    assert!(
        rig.supervisor
            .slot_editor_for(instrument.clone(), epoch, true)
            .is_err()
    );
    assert!(
        rig.supervisor
            .slot_reload_for(instrument.clone(), epoch)
            .is_err()
    );
    rig.submit(vec![Command::SetInstrument {
        track: TrackId(0),
        plugin: None,
    }]);
    assert!(
        rig.supervisor
            .slot_editor_for(instrument.clone(), new_epoch, true)
            .is_err()
    );
    assert!(
        rig.supervisor
            .slot_reload_for(instrument, new_epoch)
            .is_err()
    );
}

#[test]
fn before_load_reports_small_live_states_and_leaves_dormant_bytes_for_boundaries() {
    use crate::command::Created;
    use supervisor::{CaptureAt, SlotKey};

    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let add_insert = |rig: &Rig, strip, plugin: &str| {
        let added = rig.submit(vec![Command::AddInsert {
            strip,
            plugin: plugin.into(),
            at: None,
        }]);
        let [Created::Insert(insert)] = added.created[..] else {
            panic!("expected an insert")
        };
        SlotKey::Insert { insert }
    };
    let added = rig.submit(vec![Command::AddTrack {
        name: "No input".into(),
        role: None,
    }]);
    let [Created::Track(track)] = added.created[..] else {
        panic!("expected a track")
    };
    let dormant = add_insert(&rig, StripRef::Track { track }, DELAY);
    let large = (dormant, DELAY.into(), vec![0x5a; 1024 * 1024 + 1]);
    let session = rig.handle.view().session.clone();
    rig.open(session, vec![large.clone()]);
    let empty = add_insert(&rig, StripRef::Master, PLAIN);
    rig.wait_for("the effect with no state to run", |slots| {
        slots
            .iter()
            .any(|s| s.slot == empty && s.state == SlotState::Running)
    });
    let sound = sine_state(0.25, 1.0);
    rig.supervisor.set_state(TRACK, sound.clone()).unwrap();
    let (send, receive) = crossbeam_channel::bounded(1);
    rig.supervisor
        .before_load_with_sequence(move |_, states, _| {
            send.send(states).unwrap();
        });
    add_insert(&rig, StripRef::Master, DELAY);
    let states = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        states.iter().all(|(key, ..)| *key != dormant),
        "starting an unrelated effect published the dormant plugin state"
    );
    assert!(states.contains(&(SlotKey::Instrument { track: TRACK }, SINE.into(), sound)));
    assert!(states.contains(&(empty, PLAIN.into(), Vec::new())));

    let view = rig.handle.view();
    let saved = rig
        .supervisor
        .capture_boundary(
            view.epoch(),
            view.session.project.rev,
            CaptureAt::Checkpoint,
        )
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(saved.states.contains(&large));
}
