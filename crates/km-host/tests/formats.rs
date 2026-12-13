//! Every backend against the in-repository test plugin: `km-test-plugin`
//! is one library that is a CLAP plugin, a VST3 plugin and an LV2 plugin,
//! so CI holds the three backends to the same tests.  LV2 needs the `lv2`
//! feature (and liblilv):
//!
//! ```text
//! cargo test -p km-host --features lv2 --test formats
//! ```

mod support;

use std::f64::consts::TAU;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use support::{bundles, library};

use std::time::{Duration, Instant};

#[path = "formats/midi_effect.rs"]
mod midi_effect;

use km_ipc::client::HelperClient;
use km_ipc::handover::{finish_cycle, start_cycle, write_events, write_transport};
use km_ipc::shm::{
    Chain, EV_CC, EV_CHANNEL_PRESSURE, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_POLY_PRESSURE,
    EV_PROGRAM_CHANGE, Event, Transport,
};
use km_ipc::wire::{Edit, Format, Notice, ParamInfo, PluginDesc, Preset, Reply, Request};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ButtonPressEvent, ConnectionExt as _,
    EventMask, ImageFormat, KeyButMask, MOTION_NOTIFY_EVENT, MapState, Motion, MotionNotifyEvent,
    Window,
};
use x11rb::{CURRENT_TIME, NONE};

const RATE: u32 = 48_000;

/// The test plugin in one format.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Plugin {
    Clap,
    Vst3,
    #[cfg(feature = "lv2")]
    Lv2,
}

const ALL: &[Plugin] = &[
    Plugin::Clap,
    Plugin::Vst3,
    #[cfg(feature = "lv2")]
    Plugin::Lv2,
];

impl Plugin {
    fn format(self) -> Format {
        match self {
            Plugin::Clap => Format::Clap,
            Plugin::Vst3 => Format::Vst3,
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => Format::Lv2,
        }
    }

    fn path(self) -> PathBuf {
        match self {
            Plugin::Clap => library(),
            Plugin::Vst3 => bundles().join("KM Test Sine.vst3"),
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => bundles().join("km-test-sine.lv2"),
        }
    }

    /// The id the plugin is known by.
    fn id(self) -> &'static str {
        match self {
            Plugin::Clap => "kapellmeister.test.sine",
            Plugin::Vst3 => "4B4D544553542053494E452056535433",
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => "urn:kapellmeister:test-sine",
        }
    }

    /// The id of parameter `index` (0 gain, 1 octave).
    fn param(self, index: u32) -> u32 {
        match self {
            Plugin::Clap | Plugin::Vst3 => index + 1,
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => index,
        }
    }

    /// The velocity the plugin hears for `velocity`: LV2 gets MIDI's
    /// seven bits.
    fn heard(self, velocity: f64) -> f64 {
        match self {
            Plugin::Clap => velocity,
            Plugin::Vst3 => f64::from(velocity as f32),
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => (velocity * 127.0).round() / 127.0,
        }
    }

    fn load(self) -> (HelperClient, PluginDesc) {
        self.load_id("")
    }

    fn load_id(self, id: &str) -> (HelperClient, PluginDesc) {
        let mut helper =
            HelperClient::spawn(Path::new(env!("CARGO_BIN_EXE_km-host"))).expect("helper starts");
        let request = Request::Load {
            format: self.format(),
            path: self.path(),
            plugin_id: id.into(),
        };
        match helper.request(request, &[]) {
            Ok((Reply::Loaded(desc), _)) => (helper, desc),
            other => panic!("{self:?}: unexpected reply to Load: {other:?}"),
        }
    }
}

fn params(helper: &mut HelperClient) -> Vec<ParamInfo> {
    match helper.request(Request::GetParams, &[]).unwrap().0 {
        Reply::Params { params } => params,
        other => panic!("unexpected reply to GetParams: {other:?}"),
    }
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

#[test]
fn clap_sidechain_reaches_the_insert_before_its_latency() {
    let (helper, _) = Plugin::Clap.load_id("kapellmeister.test.delay");
    let mut s = Session::activate(Plugin::Clap, helper, 256);
    // SAFETY: the app owns the samples until the first cycle starts.
    unsafe {
        let input = &mut *s.chain.buffer_ptr(0);
        input[0][9] = 0.5;
        input[1][9] = -0.5;
        input[0][10] = 0.75;
        let key = &mut *s.chain.stages[0].key_ptr();
        key[0][9] = -0.75;
        key[1][9] = 0.25;
        key[1][10] = 1.;
    }
    let [l, r] = s.run(&[]);
    assert_eq!((l[109], r[109]), (0.125, -0.375));
    assert_eq!((l[110], r[110]), (0.75, 0.));
    assert_eq!(s.key_channels, 2);
    // SAFETY: run waited for the previous cycle. Keep the main samples intact.
    unsafe {
        for ch in &mut *s.chain.stages[0].key_ptr() {
            ch[..256].fill(0.);
        }
    }
    let [l, r] = s.run(&[]);
    assert_eq!((l[109], r[109]), (0.5, -0.5));
}

#[test]
fn vst3_sidechain_folds_both_channels_into_the_mono_aux_bus() {
    let (helper, desc) = Plugin::Vst3.load_id("4B4D54455354204B4559202056535433");
    assert!(!desc.is_instrument);
    let mut s = Session::activate(Plugin::Vst3, helper, 64);
    // SAFETY: the app owns the samples until the first cycle starts.
    unsafe {
        let input = &mut *s.chain.buffer_ptr(0);
        input[0][7..10].fill(0.5);
        input[1][7..10].fill(-0.25);
        let key = &mut *s.chain.stages[0].key_ptr();
        key[0][7] = 0.75;
        key[1][7] = 0.25;
        key[0][8] = 1.;
        key[1][8] = -1.;
        key[1][9] = -1.;
    }
    let [l, r] = s.run(&[]);
    assert_eq!(&l[7..10], &[0.25, 0.5, 0.25]);
    assert_eq!(&r[7..10], &[-0.125, -0.25, -0.125]);
    assert_eq!(s.key_channels, 1);
}

#[cfg(feature = "lv2")]
#[test]
fn lv2_sidechain_preserves_port_order_and_offsets_across_control_changes() {
    let (helper, desc) = Plugin::Lv2.load_id("urn:kapellmeister:test-zkey");
    assert!(!desc.is_instrument);
    let mut s = Session::activate(Plugin::Lv2, helper, 64);
    // SAFETY: the app owns the samples until the first cycle starts.
    unsafe {
        let input = &mut *s.chain.buffer_ptr(0);
        input[0][7..10].fill(0.5);
        input[1][7..10].fill(-0.25);
        let key = &mut *s.chain.stages[0].key_ptr();
        key[0][7] = 0.75;
        key[1][7] = 0.25;
        key[0][8] = 1.;
        key[1][9] = -1.;
    }
    let [l, r] = s.run(&[event(8, EV_PARAM, 0, 0.5)]);
    assert_eq!(&l[7..10], &[0.125, 0., 0.25]);
    assert_eq!(&r[7..10], &[-0.1875, -0.125, 0.]);
    assert_eq!(s.key_channels, 2);
}

/// A helper whose plugin is the last stage of a chain.
struct Session {
    plugin: Plugin,
    helper: HelperClient,
    chain: Chain,
    chain_fd: OwnedFd,
    key_channels: u8,
    frames: usize,
    cycle: u32,
}

impl Session {
    fn start(plugin: Plugin, frames: usize) -> Session {
        let (helper, _) = plugin.load();
        Self::activate(plugin, helper, frames)
    }

    fn activate(plugin: Plugin, mut helper: HelperClient, frames: usize) -> Session {
        let (chain, chain_fd) = Chain::create().unwrap();
        let reply = helper.activate(RATE, frames as u32, 0, None, chain_fd.as_fd());
        let Ok(Reply::Activated { key_channels, .. }) = reply else {
            panic!("{plugin:?}: {reply:?}")
        };
        Session {
            key_channels,
            plugin,
            helper,
            chain,
            chain_fd,
            frames,
            cycle: 0,
        }
    }

    /// Run one cycle with `events` and return the stereo output.
    fn run(&mut self, events: &[Event]) -> [Vec<f32>; 2] {
        self.run_from(0, events)
    }

    fn run_from(&mut self, first: usize, events: &[Event]) -> [Vec<f32>; 2] {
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
        start_cycle(&self.chain, self.cycle, first);
        let deadline = Instant::now() + Duration::from_secs(5);
        let done = finish_cycle(&self.chain, self.cycle, Duration::ZERO, Some(deadline));
        assert!(done, "{:?}: cycle {} timed out", self.plugin, self.cycle);
        // SAFETY: idle again.  Stage 0 reads buffer 0 and writes buffer 1.
        let [left, right] = unsafe { &*self.chain.buffer_ptr(1) };
        [left[..self.frames].to_vec(), right[..self.frames].to_vec()]
    }

    /// Run `blocks` cycles without events and return the left channel.
    fn run_on(&mut self, blocks: usize) -> Vec<f32> {
        (0..blocks)
            .flat_map(|_| {
                let [left, right] = self.run(&[]);
                assert_eq!(left, right, "{:?}", self.plugin);
                left
            })
            .collect()
    }
}

#[test]
fn load_reports_the_descriptor() {
    for &plugin in ALL {
        let (_helper, desc) = plugin.load();
        assert_eq!(desc.id, plugin.id(), "{plugin:?}");
        assert_eq!(desc.name, "KM Test Sine", "{plugin:?}");
        assert!(desc.is_instrument, "{plugin:?}");
        assert!(!desc.is_midi_effect, "{plugin:?}");
        assert_eq!(desc.has_editor, plugin == Plugin::Clap, "{plugin:?}");
    }
}

#[test]
fn parameters_are_listed_in_plain_units() {
    for &plugin in ALL {
        let (mut helper, _) = plugin.load();
        let gain = ParamInfo {
            id: plugin.param(0),
            name: "gain".into(),
            max: 1.0,
            default: 0.5,
            value: 0.5,
            automatable: true,
            ..ParamInfo::default()
        };
        let octave = ParamInfo {
            id: plugin.param(1),
            name: "octave".into(),
            min: -2.0,
            max: 2.0,
            steps: 4,
            automatable: true,
            ..ParamInfo::default()
        };
        assert_eq!(params(&mut helper), [gain, octave], "{plugin:?}");
    }
}

#[test]
fn a_note_starts_and_stops_on_its_frame() {
    for &plugin in ALL {
        for frames in [128, 64, 256] {
            let at = format!("{plugin:?}, {frames} frames");
            let mut s = Session::start(plugin, frames);
            let [left, right] = s.run(&[event(37, EV_NOTE_ON, 69, 0.8)]);
            assert_eq!(left, right, "{at}");
            assert!(left[..37].iter().all(|&v| v == 0.0), "{at}");
            // Gain 0.5 times the velocity times cos(0).
            let amplitude = 0.5 * plugin.heard(0.8);
            assert_eq!(left[37], amplitude as f32, "{at}");

            // A second of A4, sample by sample.
            let mut tone = left[37..].to_vec();
            tone.extend(s.run_on(RATE as usize / frames));
            let [last, _] = s.run(&[event(10, EV_NOTE_OFF, 69, 0.0)]);
            tone.extend(&last[..10]);
            for (n, &sample) in tone.iter().enumerate() {
                let expected = amplitude * (TAU * 440.0 * n as f64 / f64::from(RATE)).cos();
                assert!(
                    (f64::from(sample) - expected).abs() < 1e-5,
                    "{at}, sample {n}: {sample} is not {expected}"
                );
            }
            assert!(last[10..].iter().all(|&v| v == 0.0), "{at}");
            assert!(s.run_on(1).iter().all(|&v| v == 0.0), "{at}");
        }
    }
}

#[test]
fn an_idle_helper_applies_editor_controls_before_replying() {
    for &plugin in ALL {
        let mut s = Session::start(plugin, 128);
        let values = vec![(plugin.param(0), 0.25), (plugin.param(1), -0.875)];
        let (reply, _) = s
            .helper
            .request(Request::ApplyEditorParameters { values }, &[])
            .unwrap();
        assert_eq!(reply, Reply::Ok, "{plugin:?}");
        let current = params(&mut s.helper);
        assert_eq!(
            (current[0].id, current[0].value),
            (plugin.param(0), 0.25),
            "{plugin:?}"
        );
        // The LV2 port reports the plain input; the other two formats
        // report the plugin's quantized octave.
        let octave = match plugin {
            Plugin::Clap | Plugin::Vst3 => -1.0,
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => -0.875,
        };
        assert_eq!(
            (current[1].id, current[1].value),
            (plugin.param(1), octave),
            "{plugin:?}"
        );
        let [left, _] = s.run(&[event(0, EV_NOTE_ON, 69, 1.0)]);
        assert_eq!(left[0], 0.25, "{plugin:?}");
    }
}

#[test]
fn a_gain_change_applies_at_its_offset() {
    for &plugin in ALL {
        let note = event(0, EV_NOTE_ON, 69, 1.0);
        let gain = event(64, EV_PARAM, plugin.param(0), 0.25);
        let [plain, _] = Session::start(plugin, 128).run(&[note]);
        let [halved, _] = Session::start(plugin, 128).run(&[note, gain]);
        assert!(plain[63] != 0.0 && plain[64] != 0.0, "{plugin:?}");
        assert_eq!(halved[..64], plain[..64], "{plugin:?}");
        // Gain 0.5 -> 0.25: halving is exact in floating point.
        let expected: Vec<f32> = plain[64..].iter().map(|v| v * 0.5).collect();
        assert_eq!(halved[64..], expected, "{plugin:?}");
    }
}

#[test]
fn program_and_pressure_change_the_sound_on_their_frames() {
    for &plugin in ALL {
        let mut s = Session::start(plugin, 128);
        // Quiet sets gain to a quarter. Channel pressure sets gain, key
        // pressure changes only the velocity of the addressed voice.
        let events = [
            event(0, EV_NOTE_ON, 69, 1.0),
            event(17, EV_PROGRAM_CHANGE, 0, 1.0),
            event(43, EV_CHANNEL_PRESSURE, 0, 95.0 / 127.0),
            event(63, EV_POLY_PRESSURE, 70, 0.0),
            event(79, EV_POLY_PRESSURE, 69, 31.0 / 127.0),
            event(97, EV_CC, 7, 64.0 / 127.0),
        ]
        .map(|e| Event { chan: 12, ..e });
        let [mut left, right] = s.run(&events);
        assert_eq!(left, right, "{plugin:?}");
        // Keep the key down. Change one control on the last frame of each
        // block, ending with a host adjustment after the MIDI changes.
        for change in [
            event(127, EV_PROGRAM_CHANGE, 0, 1.0),
            event(127, EV_CHANNEL_PRESSURE, 0, 95.0 / 127.0),
            event(127, EV_PARAM, plugin.param(0), 0.75),
        ] {
            let [l, r] = s.run(&[Event { chan: 12, ..change }]);
            assert_eq!(l, r, "{plugin:?}");
            left.extend(l);
        }
        left.extend(s.run_on(1));
        let pressure = 31.0 / 127.0;
        for (frame, sample) in left.into_iter().enumerate() {
            let level = match frame {
                0..17 => 0.5,
                17..43 => 0.25,
                43..79 => 95.0 / 127.0,
                79..97 => 95.0 / 127.0 * pressure,
                97..255 => 64.0 / 127.0 * pressure,
                255..383 => 0.25 * pressure,
                383..511 => 95.0 / 127.0 * pressure,
                _ => 0.75 * pressure,
            };
            let expected = level * (TAU * 440.0 * frame as f64 / f64::from(RATE)).cos();
            assert!(
                (f64::from(sample) - expected).abs() < 1e-6,
                "{plugin:?}, frame {frame}, expected {expected}, heard {sample}"
            );
        }
    }
}

#[test]
fn state_round_trips_into_a_second_helper() {
    for &plugin in ALL {
        let mut s = Session::start(plugin, 128);
        s.run(&[
            event(0, EV_PARAM, plugin.param(0), 0.75),
            event(5, EV_PARAM, plugin.param(1), -1.0),
        ]);
        let saved = s.helper.request(Request::GetState, &[]).unwrap().1;
        if plugin == Plugin::Clap {
            let bytes = [0.75f64.to_le_bytes(), (-1.0f64).to_le_bytes()].concat();
            assert_eq!(saved, bytes);
        }

        let (mut second, _) = plugin.load();
        assert!(
            second.request(Request::SetState, b"not a state").is_err(),
            "{plugin:?} took a state that is not one"
        );
        assert_eq!(
            second.request(Request::SetState, &saved).unwrap().0,
            Reply::Ok
        );
        let values: Vec<f64> = params(&mut second).iter().map(|p| p.value).collect();
        assert_eq!(values, [0.75, -1.0], "{plugin:?}");
    }
}

fn presets(helper: &mut HelperClient) -> Vec<Preset> {
    match helper.request(Request::Presets, &[]).unwrap().0 {
        Reply::Presets { presets } => presets,
        other => panic!("unexpected reply to Presets: {other:?}"),
    }
}

#[test]
fn clap_preset_discovery_distinguishes_foreign_targets_from_untagged_presets() {
    let (mut helper, _) = Plugin::Clap.load();
    let names: Vec<_> = presets(&mut helper).into_iter().map(|p| p.name).collect();
    assert!(names.iter().any(|name| name == "Quiet"));
    assert!(names.iter().any(|name| name == "Untagged"));
    assert!(names.iter().all(|name| name != "VST3 Only"), "{names:?}");
}

#[test]
fn the_quiet_preset_loads_by_its_id_in_a_helper_that_never_listed_it() {
    for &plugin in ALL {
        let (mut helper, _) = plugin.load();
        let listed = presets(&mut helper);
        let quiet = listed.iter().find(|p| p.name == "Quiet");
        let quiet = quiet.unwrap_or_else(|| panic!("{plugin:?}: no Quiet in {listed:?}"));
        let mut s = Session::start(plugin, 128);
        let load = Request::LoadPreset {
            id: quiet.id.clone(),
        };
        assert_eq!(s.helper.request(load, &[]).unwrap().0, Reply::Ok);
        let values: Vec<f64> = params(&mut s.helper).iter().map(|p| p.value).collect();
        assert_eq!(values, [0.25, 0.0], "{plugin:?}");
        let [left, _] = s.run(&[event(0, EV_NOTE_ON, 69, 1.0)]);
        assert_eq!(left[0], (0.25 * plugin.heard(1.0)) as f32, "{plugin:?}");
        let unknown = Request::LoadPreset {
            id: "no such preset".into(),
        };
        assert!(s.helper.request(unknown, &[]).is_err(), "{plugin:?}");
    }
}

#[test]
fn an_unreadable_clap_value_is_not_a_known_undo_start() {
    let (mut helper, _) = Plugin::Clap.load();
    let (reply, _) = helper
        .request_with_params_after_load(
            Request::SetState,
            b"km-test: omit gain from the next parameter read",
            true,
        )
        .unwrap();
    let Reply::Params { params: loaded } = reply else {
        panic!("missing load parameters")
    };
    assert_eq!(loaded[0].value, loaded[0].default);
    assert!(loaded[0].assumed);
    assert!(!loaded[1].assumed);
    let reported = params(&mut helper);
    assert_eq!(reported[0].value, 0.375);
    assert!(!reported[0].assumed);
}

#[test]
fn a_replacement_can_return_its_parameters_in_the_load_reply() {
    for &plugin in ALL {
        let (mut helper, _) = plugin.load();
        let initial = params(&mut helper);
        let state = helper.request(Request::GetState, &[]).unwrap().1;
        let quiet = presets(&mut helper)
            .into_iter()
            .find(|p| p.name == "Quiet")
            .unwrap();
        let load = Request::LoadPreset { id: quiet.id };
        let (reply, _) = helper
            .request_with_params_after_load(load, &[], true)
            .unwrap();
        let Reply::Params { params: loaded } = reply else {
            panic!("{plugin:?}: preset returned {reply:?}");
        };
        assert_eq!(loaded[0].value, 0.25, "{plugin:?}");
        assert_eq!(loaded, params(&mut helper), "{plugin:?}");
        assert_ne!(loaded, initial, "{plugin:?}");

        assert_eq!(
            helper
                .request_with_params_after_load(Request::SetState, &state, true)
                .unwrap()
                .0,
            Reply::Params { params: initial },
            "{plugin:?}"
        );
        assert_eq!(
            helper
                .request_with_params_after_load(Request::SetState, &[], true)
                .unwrap()
                .0,
            Reply::Ok,
            "{plugin:?}: empty state leaves the current sound in place"
        );
        assert!(
            helper
                .request_with_params_after_load(Request::SetState, b"invalid", true)
                .is_err(),
            "{plugin:?}"
        );
    }
}

// The split fixture's controller and processor have independent copies of the sound.
fn split_helper() -> HelperClient {
    const ID: &str = "4B4D544553542053494E452053504C54";
    let (helper, desc) = Plugin::Vst3.load_id(ID);
    assert_eq!(desc.id, ID);
    helper
}

fn split_sine() -> Session {
    Session::activate(Plugin::Vst3, split_helper(), 128)
}

fn quiet_program(helper: &mut HelperClient) -> Request {
    let quiet = presets(helper)
        .into_iter()
        .find(|p| p.name == "Quiet")
        .unwrap();
    Request::LoadPreset { id: quiet.id }
}

fn assert_quiet_after_restore(state: &[u8]) {
    let mut restored = split_sine();
    restored.helper.request(Request::SetState, state).unwrap();
    let [left, _] = restored.run(&[event(0, EV_NOTE_ON, 69, 1.0)]);
    assert_eq!(left[0], 0.25, "restored processor gain");
}

#[test]
fn a_midi_program_change_switches_the_split_sine_to_quiet_on_its_frame() {
    let note = event(0, EV_NOTE_ON, 69, 1.0);
    let mut s = split_sine();
    let [reference, _] = split_sine().run(&[note]);
    // The fixture exposes a global program parameter with no channel routing.
    let program = Event {
        chan: 12,
        ..event(47, EV_PROGRAM_CHANGE, 0, 1.0)
    };
    let [sound, _] = s.run(&[note, program]);
    assert_eq!(sound[..47], reference[..47]);
    assert_ne!(reference[47], 0.0);
    for (quiet, plain) in sound[47..].iter().zip(&reference[47..]) {
        assert_eq!(*quiet, plain * 0.5);
    }
    let gain = params(&mut s.helper)
        .into_iter()
        .find(|p| p.id == Plugin::Vst3.param(0))
        .unwrap();
    assert_eq!(gain.value, 0.25);
}

#[test]
fn a_split_vst3_preset_is_saved_immediately_after_a_successful_load() {
    let mut source = split_sine();
    let quiet = quiet_program(&mut source.helper);
    let helper = &mut source.helper;
    let chain = &source.chain;
    let cycle = &mut source.cycle;
    let snapshot = std::thread::scope(|scope| {
        let capture = scope.spawn(|| {
            helper.request(quiet, &[]).unwrap();
            helper.request(Request::GetState, &[]).unwrap().1
        });
        // Drive the processor while the control thread loads and saves. No second
        // request or audio cycle is inserted between LoadPreset and GetState.
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: the chain is idle until the first cycle starts below.
        unsafe {
            write_transport(
                chain,
                Transport {
                    frames: source.frames as u32,
                    ..Transport::default()
                },
            );
        }
        while !capture.is_finished() {
            *cycle += 1;
            start_cycle(chain, *cycle, 0);
            assert!(finish_cycle(chain, *cycle, Duration::ZERO, Some(deadline)));
            assert!(Instant::now() < deadline, "preset load or capture stalled");
        }
        capture.join().unwrap()
    });
    let [left, _] = source.run(&[event(0, EV_NOTE_ON, 69, 1.0)]);
    assert_eq!(left[0], 0.25, "source processor gain");
    assert_quiet_after_restore(&snapshot);
}

#[test]
fn a_split_vst3_preset_cannot_report_success_with_stale_state_when_audio_stalls() {
    let mut source = split_sine();
    let quiet = quiet_program(&mut source.helper);
    assert_eq!(source.run(&[event(0, EV_NOTE_ON, 69, 1.0)])[0][0], 0.5);
    let before = source.helper.request(Request::GetState, &[]).unwrap().1;
    // Withhold the next cycle until the load returns. Both halves must
    // retain Default, including after the queued changes reach the processor.
    let load = source.helper.request(quiet, &[]);
    let snapshot = source.helper.request(Request::GetState, &[]).unwrap().1;
    source.run(&[event(0, EV_NOTE_OFF, 69, 0.0)]);
    let gain = source.run(&[event(0, EV_NOTE_ON, 69, 1.0)])[0][0];
    if load.is_ok() {
        assert_eq!(gain, 0.25, "acknowledged preset was never applied");
        assert_quiet_after_restore(&snapshot);
    }
    assert!(load.is_err(), "stalled processor accepted a program change");
    assert_eq!(snapshot, before, "a refused program changed saved state");
    assert_eq!(gain, 0.5, "a refused program reached the processor");
    assert_eq!(params(&mut source.helper)[0].value, 0.5);
}

#[test]
fn an_inactive_split_vst3_refuses_a_program_without_changing_either_half() {
    let mut helper = split_helper();
    let before = helper.request(Request::GetState, &[]).unwrap().1;
    let quiet = quiet_program(&mut helper);
    assert!(helper.request(quiet, &[]).is_err());
    assert_eq!(helper.request(Request::GetState, &[]).unwrap().1, before);
    assert_eq!(params(&mut helper)[0].value, 0.5);
    let mut source = Session::activate(Plugin::Vst3, helper, 128);
    assert_eq!(source.run(&[event(0, EV_NOTE_ON, 69, 1.0)])[0][0], 0.5);
}

#[test]
fn open_editor_without_a_gui_is_refused_not_fatal() {
    // The CLAP form has an editor; see the display test below.
    for &plugin in ALL.iter().filter(|&&p| p != Plugin::Clap) {
        let (mut helper, _) = plugin.load();
        let title = "no editor".into();
        assert!(
            helper
                .request(
                    Request::OpenEditor {
                        title,
                        restored: false
                    },
                    &[]
                )
                .is_err(),
            "{plugin:?}"
        );
        assert_eq!(helper.request(Request::Ping, &[]).unwrap().0, Reply::Pong);
        assert_eq!(params(&mut helper).len(), 2, "{plugin:?}");
    }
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
        let class = conn
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        match depth {
            _ if name.value == title && class.value == b"kapellmeister\0Kapellmeister\0" => {
                Some(window)
            }
            0 => None,
            _ => find_window(conn, window, title, depth - 1),
        }
    })
}

fn open_sine_editor(
    helper: &mut HelperClient,
    title: &str,
) -> (x11rb::rust_connection::RustConnection, Window, Window) {
    let request = Request::OpenEditor {
        title: title.into(),
        restored: false,
    };
    match helper.request(request, &[]) {
        Ok((Reply::EditorOpened { width, height }, _)) => assert_eq!((width, height), (256, 64)),
        other => panic!("unexpected reply to OpenEditor: {other:?}"),
    }
    let (conn, screen) = x11rb::connect(None).expect("X display");
    let root = conn.setup().roots[screen].root;
    let deadline = Instant::now() + Duration::from_secs(5);
    // Openbox may add input-only children while managing the client. The
    // gain control is the visible child listening for the entire drag.
    let drag = EventMask::EXPOSURE
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::BUTTON1_MOTION;
    let editor = loop {
        if let Some(host) = find_window(&conn, root, title.as_bytes(), 3) {
            let children = conn.query_tree(host).unwrap().reply().unwrap().children;
            if let Some(editor) = children.into_iter().find(|&child| {
                conn.get_window_attributes(child)
                    .unwrap()
                    .reply()
                    .is_ok_and(|a| {
                        a.map_state == MapState::VIEWABLE && a.all_event_masks.contains(drag)
                    })
            }) {
                break editor;
            }
        }
        assert!(
            Instant::now() < deadline,
            "embedded gain control in {title:?} is not viewable"
        );
    };

    (conn, root, editor)
}

fn sine_button(root: Window, editor: Window, response_type: u8, x: i16) -> ButtonPressEvent {
    ButtonPressEvent {
        response_type,
        detail: 1,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event: editor,
        child: NONE,
        root_x: x,
        root_y: 32,
        event_x: x,
        event_y: 32,
        state: KeyButMask::default(),
        same_screen: true,
    }
}

#[test]
#[ignore = "needs a display: scripts/with-xvfb.sh cargo test -p km-host --test formats -- --ignored"]
fn a_drag_in_the_clap_editor_is_one_gain_gesture() {
    assert!(
        std::env::var_os("WAYLAND_DISPLAY").is_none(),
        "run this under scripts/with-xvfb.sh, not on the desktop"
    );
    let (mut helper, desc) = Plugin::Clap.load();
    assert!(desc.has_editor);
    let title = format!("km-host editor test {}", std::process::id());
    let (conn, root, editor) = open_sine_editor(&mut helper, &title);

    // A press at x 4, a drag through 100 to 192 and the release there, sent
    // to the editor's window as the display sends them.
    let moved = |x| MotionNotifyEvent {
        response_type: MOTION_NOTIFY_EVENT,
        detail: Motion::NORMAL,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event: editor,
        child: NONE,
        root_x: x,
        root_y: 32,
        event_x: x,
        event_y: 32,
        state: KeyButMask::BUTTON1,
        same_screen: true,
    };
    let none = EventMask::NO_EVENT;
    conn.send_event(
        false,
        editor,
        none,
        sine_button(root, editor, BUTTON_PRESS_EVENT, 4),
    )
    .unwrap();
    conn.send_event(false, editor, none, moved(100)).unwrap();
    conn.send_event(false, editor, none, moved(192)).unwrap();
    conn.send_event(
        false,
        editor,
        none,
        sine_button(root, editor, BUTTON_RELEASE_EVENT, 192),
    )
    .unwrap();
    conn.flush().unwrap();

    let gain = Plugin::Clap.param(0);
    let edits = |helper: &HelperClient| -> Vec<Edit> {
        let notices = helper.notices.iter();
        notices
            .filter_map(|n| match n {
                Notice::ParamEdit {
                    id,
                    edit,
                    at_ns: Some(_),
                } if *id == gain => Some(*edit),
                _ => None,
            })
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !edits(&helper).contains(&Edit::End) {
        assert!(Instant::now() < deadline, "no end: {:?}", helper.notices);
        assert_eq!(helper.request(Request::Ping, &[]).unwrap().0, Reply::Pong);
    }
    let values = [4.0, 100.0, 192.0].map(|x| Edit::Value(x / 256.0));
    assert_eq!(
        edits(&helper),
        [&[Edit::Begin][..], &values, &[Edit::End]].concat()
    );
    assert_eq!(params(&mut helper)[0].value, 0.75);
    // The bar is as wide as the gain: at 0.5 it ended at x 128, at 0.75 it
    // reaches past x 150 but not x 220.
    let shade = |x: i16| {
        let image = conn.get_image(ImageFormat::Z_PIXMAP, editor, x, 32, 1, 1, !0);
        image.unwrap().reply().unwrap().data[0]
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while shade(150) <= shade(220) {
        assert!(Instant::now() < deadline, "the bar is not drawn for 0.75");
    }
    helper.request(Request::CloseEditor, &[]).unwrap();
    let restored = Request::OpenEditor {
        title: title.clone(),
        restored: true,
    };
    assert!(matches!(
        helper.request(restored, &[]).unwrap().0,
        Reply::EditorOpened { .. }
    ));
    let window = find_window(&conn, root, title.as_bytes(), 3).expect("the restored window");
    let user_time = conn
        .intern_atom(false, b"_NET_WM_USER_TIME")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let hint = conn
        .get_property(false, window, user_time, AtomEnum::CARDINAL, 0, 1)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(
        hint.value32().and_then(|mut values| values.next()),
        Some(0),
        "a restored editor must map without taking the keyboard focus"
    );
    helper.request(Request::CloseEditor, &[]).unwrap();
    assert_eq!(helper.request(Request::Ping, &[]).unwrap().0, Reply::Pong);
}

#[test]
#[ignore = "needs the private display from scripts/with-xvfb.sh"]
fn a_clap_replacement_keeps_native_edits_with_their_sound() {
    assert_eq!(std::env::var("KM_XVFB").as_deref(), Ok("1"));
    let mut s = Session::start(Plugin::Clap, 128);
    let known = s.helper.request(Request::GetState, &[]).unwrap().1;
    let preset = presets(&mut s.helper)[0].id.clone();
    let title = format!("CLAP replacement {}", std::process::id());
    let (conn, root, editor) = open_sine_editor(&mut s.helper, &title);
    let replace = [
        (Request::SetState, known.as_slice(), true),
        (Request::LoadPreset { id: preset }, &[], true),
        (Request::SetState, b"invalid".as_slice(), false),
    ];
    for (request, blob, success) in replace {
        for kind in [BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT] {
            conn.send_event(
                false,
                editor,
                EventMask::NO_EVENT,
                sine_button(root, editor, kind, 192),
            )
            .unwrap();
        }
        conn.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while params(&mut s.helper)[0].value != 0.75 {
            assert!(
                Instant::now() < deadline,
                "source edit did not reach the plugin"
            );
        }
        // The helper has serviced the real editor, but the device has not
        // supplied a block to carry its Begin/Value/End yet.
        s.helper.notices.clear();
        let preset = matches!(request, Request::LoadPreset { .. });
        assert_eq!(s.helper.request(request, blob).is_ok(), success);
        let at_reply = s.helper.notices.len();
        s.run(&[]);
        // The helper serves the plugin at the beginning of each IPC turn.
        for _ in 0..2 {
            s.helper.request(Request::Ping, &[]).unwrap();
        }
        let source_value = |n: &Notice| {
            matches!(n, Notice::ParamEdit {
            id, edit: Edit::Value(0.75), ..
        } if *id == Plugin::Clap.param(0))
        };
        if success {
            assert!(
                !s.helper.notices.iter().skip(at_reply).any(source_value),
                "old gain crossed the replacement reply"
            );
            if preset {
                assert!(
                    s.helper
                        .notices
                        .iter()
                        .skip(at_reply)
                        .any(|n| matches!(n, Notice::ParamsChanged)),
                    "new preset rescan was lost"
                );
            } else {
                assert!(
                    s.helper.notices.iter().take(at_reply).any(source_value),
                    "the supervisor needs the flushed gesture before the state reply"
                );
            }
        } else {
            assert!(
                s.helper.notices.iter().any(source_value),
                "failed replacement lost its source value"
            );
            assert!(s.helper.notices.iter().any(|n| matches!(n,
                Notice::ParamEdit { id, edit: Edit::End, at_ns: Some(_) }
                    if *id == Plugin::Clap.param(0))));
        }
    }
}
