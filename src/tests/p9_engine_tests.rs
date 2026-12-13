// The mixer against real helpers: the test plugin's instrument on tracks,
// its 100-frame delay (with a gain, id 1) as an insert on tracks, buses and
// the master.  A1 is a cosine from phase 0, so a path that arrives early or
// late shows up sample by sample.

use super::*;
use crate::command::Created;
use crate::model::{AutoPoint, ParamTarget};

/// What the test delay delays by.
const LATENCY: usize = 100;
/// Where the note a sixteenth into a bar sounds, through the limiter, with
/// no plugin latency.
const NOTE: usize = 240 * SAMPLES_PER_TICK + LIMITER_DELAY;
/// Blocks in half a bar: past the end of that note.
const HALF: usize = BAR / 2 / 128;

impl Rig {
    /// Add the test delay to `strip` and wait until it runs.
    fn add_delay(&mut self, strip: StripRef) -> InsertId {
        let done = self.submit(vec![Command::AddInsert {
            strip,
            plugin: DELAY.into(),
            at: None,
        }]);
        let Some(Created::Insert(insert)) = done.created.first().copied() else {
            panic!("no insert created: {:?}", done.created);
        };
        self.wait_for("the delay to run", |s| {
            s.iter().any(|i| {
                i.slot == supervisor::SlotKey::Insert { insert } && i.state == SlotState::Running
            })
        });
        self.run(1);
        insert
    }

    fn slot(&self, slot: supervisor::SlotKey) -> StripInfo {
        let status = self.supervisor.status();
        let found = status.iter().find(|i| i.slot == slot);
        found
            .cloned()
            .unwrap_or_else(|| panic!("{slot:?} is not running"))
    }
}

pub(super) fn first_sound(left: &[f32]) -> Option<usize> {
    left.iter().position(|s| *s != 0.0)
}

/// `left` from `at` on is a 440 Hz cosine from phase 0 of `amplitude`.
#[track_caller]
pub(super) fn assert_cosine(left: &[f32], at: usize, amplitude: f64) {
    for (n, sample) in left[at..at + 400].iter().enumerate() {
        let want = amplitude * (std::f64::consts::TAU * 440.0 * n as f64 / f64::from(RATE)).cos();
        assert!(
            (f64::from(*sample) - want).abs() < 1e-4,
            "sample {n} after {at}: {sample} against {want}"
        );
    }
}

#[test]
fn instrument_power_stops_held_notes_and_drains_inserts_without_reloading() {
    for (parallel, delay) in [(false, false), (false, true), (true, true)] {
        let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
            return;
        };
        rig.engine = rig.engine.with_parallel_chains(parallel);
        if delay {
            rig.add_delay(StripRef::Track { track: TRACK });
        }
        let helper = rig.strip().pid.unwrap();
        let power = |bypass| Command::BypassInstrument {
            track: TRACK,
            plugin: SINE.into(),
            bypass,
        };
        assert!(peak(&rig.play(8)) > 0.4);
        rig.submit(vec![power(true)]);
        rig.sync();
        assert_eq!(
            peak(&rig.run(4)),
            0.0,
            "an insert cannot replay the previous block"
        );
        rig.submit(vec![power(false)]);
        rig.sync();
        assert_eq!(peak(&rig.run(4)), 0.0, "a held note cannot resume");
        assert!(peak(&rig.bar(1)) > 0.4);
        assert_eq!(rig.strip().pid, Some(helper));
    }
}

#[test]
fn an_insert_delays_and_scales_its_track_until_it_is_bypassed() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let info = rig.slot(supervisor::SlotKey::Insert { insert: delay });
    assert_eq!(
        (info.latency, info.strip),
        (100, StripRef::Track { track: TRACK })
    );
    let half = rig.play(HALF);
    assert_eq!(first_sound(&half), Some(NOTE + LATENCY));
    assert_cosine(&half, NOTE + LATENCY, 0.5);

    rig.submit(vec![Command::SetInsertParam {
        insert: delay,
        id: 1,
        value: 0.5,
    }]);
    rig.sync();
    let bar = rig.bar(1);
    assert_eq!(first_sound(&bar), Some(NOTE + LATENCY));
    assert_cosine(&bar, NOTE + LATENCY, 0.25);

    // Bypassed, it stays loaded but the track neither waits for it nor
    // goes through it.
    rig.submit(vec![Command::BypassInsert {
        insert: delay,
        bypass: true,
    }]);
    rig.sync();
    let bar = rig.bar(3);
    assert_eq!(first_sound(&bar), Some(NOTE));
    assert_cosine(&bar, NOTE, 0.5);
    let info = rig.slot(supervisor::SlotKey::Insert { insert: delay });
    assert_eq!(info.state, SlotState::Running);
}

#[test]
fn a_track_without_inserts_waits_for_the_latest_track() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let done = rig.submit(vec![Command::AddTrack {
        name: "Dry".into(),
        role: None,
    }]);
    let Some(Created::Track(dry)) = done.created.first().copied() else {
        panic!("no track created: {:?}", done.created);
    };
    rig.submit(vec![
        Command::SetInstrument {
            track: dry,
            plugin: Some(SINE.into()),
        },
        Command::AddClip {
            track: dry,
            name: None,
            bars: Some(1),
            notes: Some(a4_on_the_second_sixteenth()),
            launch: Some(true),
        },
    ]);
    rig.wait_for("both instruments to run", |s| {
        s.iter().filter(|i| i.state == SlotState::Running).count() == 2
    });
    let half_gain = |track| Command::SetMix {
        track,
        gain: Some(0.5),
        pan: None,
        mute: None,
        solo: None,
    };
    rig.submit(vec![half_gain(TRACK), half_gain(dry)]);
    rig.add_delay(StripRef::Track { track: TRACK });
    let half = rig.play(HALF);
    // Both quarter-strength notes arrive together, in phase.
    assert_eq!(first_sound(&half), Some(NOTE + LATENCY));
    assert_cosine(&half, NOTE + LATENCY, 0.5);
}

#[test]
fn a_send_feeds_its_bus_and_the_track_waits_for_the_bus_and_master() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let done = rig.submit(vec![Command::AddBus {
        name: "Echo".into(),
    }]);
    let Some(Created::Bus(bus)) = done.created.first().copied() else {
        panic!("no bus created: {:?}", done.created);
    };
    rig.submit(vec![Command::SetSend {
        track: TRACK,
        bus,
        level: Some(0.5),
    }]);
    rig.add_delay(StripRef::Bus { bus });
    let half = rig.play(HALF);
    // Straight through (0.5) and by the bus (0.25), at once.
    assert_eq!(first_sound(&half), Some(NOTE + LATENCY));
    assert_cosine(&half, NOTE + LATENCY, 0.75);

    let set_bus = |gain| Command::SetBusMix {
        bus,
        gain: Some(gain),
        pan: None,
        mute: None,
    };
    rig.submit(vec![set_bus(0.0), Command::SetMasterGain { gain: 0.5 }]);
    rig.sync();
    let bar = rig.bar(1);
    assert_eq!(first_sound(&bar), Some(NOTE + LATENCY));
    assert_cosine(&bar, NOTE + LATENCY, 0.25);

    // The master's inserts come after every track and bus.
    rig.submit(vec![set_bus(2.0), Command::SetMasterGain { gain: 1.0 }]);
    let master = rig.add_delay(StripRef::Master);
    rig.submit(vec![Command::SetInsertParam {
        insert: master,
        id: 1,
        value: 0.5,
    }]);
    rig.sync();
    let bar = rig.bar(3);
    assert_eq!(first_sound(&bar), Some(NOTE + 2 * LATENCY));
    assert_cosine(&bar, NOTE + 2 * LATENCY, 0.5);
}

#[test]
fn a_pre_send_follows_inserts_and_mute_when_the_fader_is_down() {
    use crate::model::SendTap;
    let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let add = rig.submit(vec![Command::AddBus {
        name: "Plate".into(),
    }]);
    let Created::Bus(bus) = add.created[0] else {
        panic!("no bus")
    };
    let insert = rig.add_delay(StripRef::Track { track: TRACK });
    let tap = |tap| Command::SetSendTap {
        track: TRACK,
        bus,
        tap,
    };
    let mute = |mute| Command::SetMix {
        track: TRACK,
        gain: Some(0.),
        pan: Some(1.),
        mute: Some(mute),
        solo: None,
    };
    rig.submit(vec![
        Command::SetInsertParam {
            insert,
            id: 1,
            value: 0.5,
        },
        Command::SetSend {
            track: TRACK,
            bus,
            level: Some(0.5),
        },
        mute(false),
    ]);
    rig.sync();
    assert_eq!(first_sound(&rig.play(HALF)), None);
    rig.submit(vec![tap(SendTap::Pre)]);
    rig.sync();
    let bar = rig.bar(1);
    assert_eq!(first_sound(&bar), Some(NOTE + LATENCY));
    assert_cosine(&bar, NOTE + LATENCY, 0.125);
    rig.submit(vec![mute(true)]);
    rig.sync();
    assert_eq!(first_sound(&rig.bar(3)), None);
    rig.submit(vec![mute(false), tap(SendTap::Post)]);
    rig.sync();
    assert_eq!(first_sound(&rig.bar(5)), None);
}

#[test]
fn a_return_keys_two_inserts_after_the_synth_and_clears_on_disconnect() {
    use crate::model::{SendTap, Sidechain};
    for parallel in [false, true] {
        let Some(mut rig) = Rig::start(64, 100., a4_on_the_second_sixteenth()) else {
            return;
        };
        rig.engine = rig.engine.with_parallel_chains(parallel);
        let done = rig.submit(vec![
            Command::AddTrack {
                name: "Trigger".into(),
                role: None,
            },
            Command::AddBus {
                name: "Duck".into(),
            },
        ]);
        let [Created::Track(source), Created::Bus(bus)] = done.created[..] else {
            panic!()
        };
        rig.submit(vec![
            Command::SetInstrument {
                track: source,
                plugin: Some(SINE.into()),
            },
            Command::AddClip {
                track: source,
                name: None,
                bars: Some(1),
                notes: Some(a4_on_the_second_sixteenth()),
                launch: Some(true),
            },
            Command::SetMix {
                track: source,
                gain: Some(0.),
                pan: None,
                mute: None,
                solo: None,
            },
            Command::SetSend {
                track: source,
                bus,
                level: Some(1.),
            },
            Command::SetSendTap {
                track: source,
                bus,
                tap: SendTap::Pre,
            },
            Command::SetBusMix {
                bus,
                gain: Some(0.5),
                pan: None,
                mute: None,
            },
        ]);
        rig.wait_for("both instruments", |s| {
            s.iter().filter(|i| i.state == SlotState::Running).count() == 2
        });
        let from = StripRef::Bus { bus };
        rig.add_delay(from);
        let a = rig.add_delay(StripRef::Track { track: TRACK });
        let b = rig.add_delay(StripRef::Track { track: TRACK });
        let info = |rig: &Rig, id| {
            rig.supervisor
                .keys()
                .into_iter()
                .find(|k| k.insert == id)
                .unwrap()
        };
        let view = rig.handle.view();
        assert_eq!(
            info(&rig, a).instance,
            view.session.project.insert(a).unwrap().2.instance()
        );
        assert_ne!(info(&rig, a).instance, info(&rig, b).instance);
        assert_eq!(info(&rig, a).channels, 2);
        assert_eq!(info(&rig, b).level, [0.; 2]);
        let key = |insert, enabled| Command::SetSidechain {
            insert,
            sidechain: Some(Sidechain {
                source: from,
                enabled,
            }),
        };
        rig.submit(vec![key(a, true), key(b, true)]);
        rig.sync();
        assert_eq!((info(&rig, a).delay, info(&rig, b).delay), (0, LATENCY));
        // The bus runs first. The synth waits one delay, and the second
        // insert's sidechain waits for the first insert's processing.
        let at = NOTE + 3 * LATENCY;
        let left = rig.play((at + 500).div_ceil(rig.frames));
        assert_eq!(first_sound(&left), Some(at));
        for (i, &sample) in left[at..at + 400].iter().enumerate() {
            let x = (std::f64::consts::TAU * 440. * i as f64 / f64::from(RATE)).cos();
            let want = 0.25 * x + 0.5 * x * (1. - 0.25 * x.abs()).powi(2);
            assert!(
                (sample as f64 - want).abs() < 1e-4,
                "{parallel} sample {i}: {sample} vs {want}"
            );
        }
        assert!(info(&rig, b).level.iter().all(|v| *v > 0.2));
        // Switch both keys off during the held note, while their last
        // block was nonzero. No helper may reuse that block.
        rig.submit(vec![
            key(a, false),
            Command::SetSidechain {
                insert: b,
                sidechain: None,
            },
        ]);
        rig.sync();
        assert_eq!(info(&rig, a).level, [0.; 2]);
        assert_eq!(info(&rig, b).level, [0.; 2]);
        let start = rig.song;
        let left = rig.run(16);
        // The return now follows both inserts as an ordinary bus.
        // The three delays still determine the same output position.
        assert_eq!(rig.engine.delays().1, 3 * LATENCY);
        for (i, &sample) in left.iter().enumerate().skip(4 * LATENCY) {
            let want = 0.75
                * (std::f64::consts::TAU * 440. * (start + i - at) as f64 / f64::from(RATE)).cos();
            assert!(
                (sample as f64 - want).abs() < 1e-4,
                "disconnected sample {i}: {sample} vs {want}"
            );
        }
    }
}

#[test]
fn nested_group_faders_and_sends_reach_the_mix_once_in_either_engine_mode() {
    use crate::model::SendTap;
    for parallel in [false, true] {
        let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
            return;
        };
        rig.engine = rig.engine.with_parallel_chains(parallel);
        let group = |track| Command::GroupTracks {
            tracks: vec![track],
            name: "Band".into(),
        };
        let Created::Track(inner) = rig.submit(vec![group(TRACK)]).created[0] else {
            panic!()
        };
        let done = rig.submit(vec![
            group(inner),
            Command::AddBus {
                name: "Room".into(),
            },
        ]);
        let [Created::Track(outer), Created::Bus(bus)] = done.created[..] else {
            panic!()
        };
        let gain = |track| Command::SetMix {
            track,
            gain: Some(0.5),
            pan: None,
            mute: None,
            solo: None,
        };
        let tap = |tap| Command::SetSendTap {
            track: inner,
            bus,
            tap,
        };
        rig.submit(vec![
            gain(inner),
            gain(outer),
            Command::SetSend {
                track: inner,
                bus,
                level: Some(0.25),
            },
        ]);
        rig.sync();
        // 0.5 * 0.5 * 0.5 dry and 0.5 * 0.5 * 0.25 through the return.
        assert_cosine(&rig.play(HALF), NOTE, 0.1875);
        rig.submit(vec![Command::Stop]);
        rig.sync();
        let insert = rig.add_delay(StripRef::Track { track: inner });
        rig.add_delay(StripRef::Track { track: outer });
        rig.add_delay(StripRef::Bus { bus });
        rig.submit(vec![
            Command::SetInsertParam {
                insert,
                id: 1,
                value: 0.5,
            },
            tap(SendTap::Pre),
        ]);
        rig.sync();
        let bar = rig.play(HALF);
        let at = NOTE + 3 * LATENCY;
        assert_eq!(first_sound(&bar), Some(at));
        assert_cosine(&bar, at, 0.125);
        rig.submit(vec![Command::SetMix {
            track: outer,
            gain: None,
            pan: None,
            mute: Some(true),
            solo: None,
        }]);
        rig.sync();
        assert_eq!(first_sound(&rig.bar(1)), None);
    }
}

#[test]
fn send_delays_keep_the_mute_state_of_each_input_sample() {
    use crate::engine::supervisor::ListenPoint;
    use crate::model::SendTap::{Post, Pre};
    let Some(mut rig) = Rig::start(64, 50.0, vec![]) else {
        return;
    };
    rig.add_delay(StripRef::Track { track: TRACK });
    let done = rig.submit(vec![
        Command::AddTrack {
            name: "Voice".into(),
            role: None,
        },
        Command::AddBus {
            name: "Plate".into(),
        },
    ]);
    let [Created::Track(track), Created::Bus(bus)] = done.created[..] else {
        panic!("missing track or bus")
    };
    let mut input = rig.supervisor.pcm_input(track).unwrap();
    let stem = rig.supervisor.stem(ListenPoint::Bus(bus)).unwrap();
    let mute = |mute| Command::SetMix {
        track,
        gain: None,
        pan: None,
        mute: Some(mute),
        solo: None,
    };
    let tap = |tap| Command::SetSendTap { track, bus, tap };
    rig.submit(vec![Command::SetSend {
        track,
        bus,
        level: Some(1.),
    }]);

    // The entire pulse leaves the input in one block, but reaches the
    // return only after the switch thanks to the other track's delay.
    let mut pulse = [0.; 64];
    pulse[..56].fill(0.25);
    for (before, after) in [(Post, Post), (Pre, Pre), (Post, Pre)] {
        for muted in [true, false] {
            rig.submit(vec![mute(muted), tap(before)]);
            rig.sync();
            let start = stem.written();
            assert_eq!(input.push(&pulse, RATE), pulse.len());
            rig.run(1);
            rig.submit(vec![mute(!muted), tap(after)]);
            rig.sync();
            rig.run(3);
            let audio = stem.read_since(start).unwrap();
            let heard = audio.iter().filter(|s| **s != [0.; 2]).count();
            assert_eq!(
                heard,
                if muted { 0 } else { 56 },
                "{before:?} to {after:?}, muted {muted}"
            );
        }
    }
}

#[test]
fn switching_a_send_to_pre_keeps_audio_already_in_the_compensation_delay() {
    let Some(mut rig) = Rig::start(64, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let done = rig.submit(vec![
        Command::AddTrack {
            name: "Slow".into(),
            role: None,
        },
        Command::AddBus {
            name: "Plate".into(),
        },
    ]);
    let [Created::Track(slow), Created::Bus(bus)] = done.created[..] else {
        panic!("missing track or bus")
    };
    rig.submit(vec![Command::SetInstrument {
        track: slow,
        plugin: Some(SINE.into()),
    }]);
    rig.wait_for("both instruments to run", |s| {
        s.iter().filter(|i| i.state == SlotState::Running).count() == 2
    });
    rig.add_delay(StripRef::Track { track: slow });
    rig.submit(vec![
        Command::SetMix {
            track: TRACK,
            gain: Some(0.),
            pan: None,
            mute: None,
            solo: None,
        },
        Command::SetSend {
            track: TRACK,
            bus,
            level: Some(0.5),
        },
    ]);
    rig.sync();
    // The dry synth started in the last block. Its first samples are
    // still waiting for the slow strip when we switch taps.
    let played = (NOTE - LIMITER_DELAY).div_ceil(rig.frames);
    assert_eq!(first_sound(&rig.play(played)), None);
    rig.submit(vec![Command::SetSendTap {
        track: TRACK,
        bus,
        tap: crate::model::SendTap::Pre,
    }]);
    rig.sync();
    let at = NOTE + LATENCY - rig.song;
    let left = rig.run(8);
    assert_eq!(first_sound(&left), Some(at));
    assert_cosine(&left, at, 0.25);
}

#[test]
fn keyed_insert_parameter_changes_travel_with_the_synth_or_pcm_input() {
    use crate::model::{LanePoint, LaneTarget, Sidechain};
    for pcm in [true, false] {
        let Some(mut rig) = Rig::start(64, 100., a4_all_bar()) else {
            return;
        };
        let Created::Track(source) = rig
            .submit(vec![Command::AddTrack {
                name: "Silent key".into(),
                role: None,
            }])
            .created[0]
        else {
            panic!()
        };
        rig.submit(vec![Command::SetInstrument {
            track: source,
            plugin: Some(SINE.into()),
        }]);
        let mut external = pcm.then(|| {
            rig.submit(vec![Command::SetInstrument {
                track: TRACK,
                plugin: None,
            }]);
            rig.supervisor.pcm_input(TRACK).unwrap()
        });
        let from = StripRef::Track { track: source };
        rig.add_delay(from);
        let insert = rig.add_delay(StripRef::Track { track: TRACK });
        let clip = rig
            .handle
            .view()
            .session
            .project
            .track(TRACK)
            .unwrap()
            .clips[0]
            .id;
        let point = |tick, value| LanePoint {
            tick,
            value,
            curve: 0.,
        };
        rig.submit(vec![
            Command::SetSidechain {
                insert,
                sidechain: Some(Sidechain {
                    source: from,
                    enabled: true,
                }),
            },
            Command::PlaceClip {
                clip,
                start: 0,
                len: 960,
                offset: None,
            },
            Command::SetTimelineAutomation {
                track: TRACK,
                target: LaneTarget::Parameter {
                    insert: Some(insert),
                    id: 1,
                },
                enabled: None,
                mode: None,
                points: Some(vec![point(0, 1.), point(16, 1.), point(17, 0.5)]),
            },
        ]);
        rig.sync();
        if let Some(input) = &mut external {
            assert_eq!(input.push(&[0.5; 4096], RATE), 4096);
        }
        let left = rig.play_with(Command::PlayTimeline, 16);
        // The test effect applies gain at its output. The 100-frame
        // main-input hold must shift the automation by exactly that much.
        let step = 17 * SAMPLES_PER_TICK + LATENCY + LIMITER_DELAY;
        let attack = 2 * LATENCY + LIMITER_DELAY;
        for (i, &sample) in left
            .iter()
            .enumerate()
            .skip(step - LATENCY)
            .take(2 * LATENCY)
        {
            let gain = if i < step { 0.5 } else { 0.25 };
            let phase = if pcm {
                1.
            } else {
                (std::f64::consts::TAU * 440. * (i - attack) as f64 / f64::from(RATE)).cos()
            };
            assert!(
                (f64::from(sample) - gain * phase).abs() < 1e-4,
                "pcm={pcm} sample {i}: {sample} vs {}",
                gain * phase
            );
        }
    }
}

#[test]
fn automation_moves_an_insert_parameter_on_its_frame() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let clip = rig.handle.view().session.project.tracks[0].clips[0].id;
    let point = |tick, value| AutoPoint { tick, value };
    rig.submit(vec![Command::SetAutomation {
        allow_tail: false,
        clip,
        target: ParamTarget {
            insert: Some(delay),
            id: 1,
        },
        points: vec![point(0, 1.0), point(999, 1.0), point(1000, 0.5)],
    }]);
    rig.run(1);
    let bar = rig.play(BAR / 128);
    let start = LATENCY + LIMITER_DELAY;
    assert_eq!(first_sound(&bar), Some(start));
    // The gain halves on tick 1000's frame, where the delay sends it out.
    let step = 1000 * SAMPLES_PER_TICK + LIMITER_DELAY;
    let phase = |n: usize| (std::f64::consts::TAU * 440.0 * (n - start) as f64 / 48_000.0).cos();
    for (n, sample) in bar.iter().enumerate().skip(step - 200).take(400) {
        let gain = if n < step { 0.5 } else { 0.25 };
        let want = gain * phase(n);
        assert!(
            (f64::from(*sample) - want).abs() < 1e-4,
            "sample {n}: {sample} against {want}"
        );
    }
}

#[test]
fn a_removed_insert_comes_back_with_its_state_on_undo() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let slot = supervisor::SlotKey::Insert { insert: delay };
    let state = 0.25f64.to_le_bytes().to_vec();
    rig.supervisor.slot_set_state(slot, state.clone()).unwrap();
    rig.submit(vec![Command::RemoveInsert { insert: delay }]);
    rig.wait_for("the delay to go", |s| s.iter().all(|i| i.slot != slot));
    let undone = rig.handle.undo().recv_timeout(Duration::from_secs(2));
    assert!(matches!(undone, Ok(Some(_))), "{undone:?}");
    rig.wait_for("the delay to return", |s| {
        s.iter()
            .any(|i| i.slot == slot && i.state == SlotState::Running)
    });
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), state);
}

#[test]
fn a_crashed_insert_leaves_its_track_playing_until_it_is_reloaded() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let slot = supervisor::SlotKey::Insert { insert: delay };
    rig.submit(vec![Command::SetInsertParam {
        insert: delay,
        id: 1,
        value: 0.5,
    }]);
    rig.sync();
    let half = rig.play(HALF);
    assert_cosine(&half, NOTE + LATENCY, 0.25);

    signal(rig.slot(slot).pid.unwrap(), rustix::process::Signal::KILL);
    rig.wait_for("the crash to be seen", |s| {
        s.iter()
            .any(|i| i.slot == slot && i.state == SlotState::Crashed)
    });
    assert_eq!(rig.strip().state, SlotState::Running, "the instrument");
    rig.run(1);
    let bar = rig.bar(1);
    assert_eq!(first_sound(&bar), Some(NOTE));
    assert_cosine(&bar, NOTE, 0.5);

    rig.supervisor.slot_reload(slot).unwrap();
    rig.run(1);
    // With its gain from the project again.
    let bar = rig.bar(3);
    assert_eq!(first_sound(&bar), Some(NOTE + LATENCY));
    assert_cosine(&bar, NOTE + LATENCY, 0.25);
}

#[test]
fn a_stuck_insert_is_the_plugin_stopped() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let slot = supervisor::SlotKey::Insert { insert: delay };
    assert!(peak(&rig.play(BAR / 128)) > 0.4);
    let pid = rig.slot(slot).pid.unwrap();
    // Give the single attack the offline allowance, then exercise the live deadline.
    rig.engine = rig.engine.with_deadline(crate::engine::DEADLINE);
    signal(pid, rustix::process::Signal::STOP);
    rig.wait_for("the stuck delay to be stopped", |s| {
        s.iter()
            .any(|i| i.slot == slot && i.state == SlotState::Crashed)
    });
    let info = rig.slot(slot);
    assert_eq!(
        info.message.as_deref(),
        Some("stopped responding and was stopped")
    );
    assert_eq!(rig.strip().state, SlotState::Running, "the instrument");
    rig.run(4);
    // The instrument plays on, through a new chain.
    assert!(peak(&rig.run(BAR / 128)) > 0.4);
}

#[test]
fn a_listen_ring_keeps_the_newest_frames_and_leaves_out_what_was_overwritten() {
    use crate::engine::listen::{ListenRing, intact};
    use km_ipc::shm::MAX_FRAMES;
    let ring = ListenRing::new(100);
    assert!(ring.read(10).is_empty());
    let block: Vec<f32> = (0..300).map(|i| i as f32).collect();
    ring.write(&block, &block);
    let newest = ring.read(4);
    assert_eq!(newest, [[296.0; 2], [297.0; 2], [298.0; 2], [299.0; 2]]);
    assert_eq!(ring.read(1_000).len(), 300, "only what it heard");
    // Round and round: 10 s at 100 Hz plus two blocks of room.
    for _ in 0..20 {
        ring.write(&block, &block);
    }
    let last = ring.read(1_000);
    assert_eq!(last.len(), 1_000);
    assert_eq!(last.last(), Some(&[299.0; 2]));
    assert_eq!(last[999 - 300], [299.0; 2], "one block back");
    // Copying frames 50..1050 while the writer went on to 4000: up to a
    // block past 4000, it may have overwritten the oldest of them.
    let len = 1_000 + 2 * MAX_FRAMES as u64;
    let safe = 4_000 + MAX_FRAMES as u64 - len;
    assert!((50..1_050).contains(&safe));
    assert_eq!(intact(50, 1_050, 4_000, len), safe..1_050);
    assert_eq!(intact(50, 1_050, 1_050, len), 50..1_050);
    assert!(intact(50, 1_050, 9_000, len).is_empty(), "all overwritten");
}

#[test]
fn audition_reaches_the_device_but_stays_out_of_listening_and_stems() {
    use crate::command::TakeSpec;
    use crate::engine::supervisor::ListenPoint;
    use crate::model::TakeId;
    // The original clip would play just after the solo ends at sample 7680.
    let mut notes = a4_on_the_second_sixteenth();
    notes[0].start = 320;
    let Some(mut rig) = Rig::start(128, 50.0, notes) else {
        return;
    };
    let done = rig.submit(vec![Command::RecordTakes {
        track: TRACK,
        name: "Chorus".into(),
        len: 3840,
        takes: vec![TakeSpec {
            notes: a4_on_the_second_sixteenth(),
            midi: vec![],
        }],
    }]);
    let Created::Clip(clip) = done.created[0] else {
        panic!("no clip")
    };
    rig.add_delay(StripRef::Track { track: TRACK });
    let track = ListenPoint::Track(TRACK);
    rig.supervisor.listen(track, 1.0).unwrap();
    let stem = rig.supervisor.stem(track).unwrap();
    rig.sync();
    let start = stem.written();
    let audition = Command::AuditionTake {
        clip,
        take: Some(TakeId(1)),
    };
    let heard = rig.play_with(audition, 60);
    assert_eq!(first_sound(&heard), Some(NOTE + LATENCY));
    assert_cosine(&heard, NOTE + LATENCY, 0.5);
    assert_eq!(stem.written(), start, "the ring pauses during the solo");
    rig.submit(vec![Command::AuditionTake { clip, take: None }]);
    let stopped = rig.run(4);
    assert_eq!(first_sound(&stopped[LATENCY + LIMITER_DELAY..]), None);
    assert!(stem.written() > start, "the ring resumes after the switch");
    for point in [track, ListenPoint::Master] {
        let heard = rig.supervisor.listen(point, 1.0).unwrap();
        assert!(heard.frames.iter().all(|f| f == &[0.; 2]), "{point:?}");
    }
    assert!(
        stem.read_since(start)
            .unwrap()
            .iter()
            .all(|f| f == &[0.; 2])
    );
}

#[test]
fn listening_keeps_the_master_as_heard_and_a_track_from_its_first_listen() {
    use crate::engine::supervisor::ListenPoint;
    let Some(mut rig) = Rig::start(128, 50.0, a4_on_the_second_sixteenth()) else {
        return;
    };
    let half = rig.play(HALF);
    let master = rig.supervisor.listen(ListenPoint::Master, 1.0).unwrap();
    assert_eq!(master.sample_rate, RATE);
    let heard: Vec<f32> = master.frames.iter().map(|[l, _]| *l).collect();
    assert_eq!(heard, half, "the last second is the song so far");

    let track = ListenPoint::Track(TRACK);
    assert!(rig.supervisor.listen(track, 1.0).unwrap().frames.is_empty());
    rig.sync();
    let bar = rig.bar(1);
    let kept = rig.supervisor.listen(track, 2.0).unwrap();
    let left: Vec<f32> = kept.frames.iter().map(|[l, _]| *l).collect();
    // The track before the limiter: its note a sixteenth into the bar,
    // without the limiter's delay.
    let note = left.len() - BAR + 240 * SAMPLES_PER_TICK;
    assert_eq!(first_sound(&left), Some(note));
    assert_cosine(&left, note, 0.5);
    assert_eq!(first_sound(&bar), Some(NOTE), "the master as before");
    assert!(rig.supervisor.listen(track, f32::NAN).is_err());
}

#[test]
fn live_volume_automation_stays_with_a_delayed_note_across_loop_seams() {
    use crate::model::{LanePoint, LaneTarget, LoopRegion};
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    rig.add_delay(StripRef::Track { track: TRACK });
    let clip = rig.handle.view().session.project.tracks[0].clips[0].id;
    rig.submit(vec![
        Command::PlaceClip {
            clip,
            start: 0,
            len: 60,
            offset: None,
        },
        Command::SetTimelineAutomation {
            track: TRACK,
            target: LaneTarget::Volume,
            points: Some(vec![
                LanePoint {
                    tick: 0,
                    value: 0.,
                    curve: 1.,
                },
                LanePoint {
                    tick: 60,
                    value: 1.,
                    curve: 0.,
                },
            ]),
            enabled: None,
            mode: None,
        },
        Command::SetLoopRegion {
            region: Some(LoopRegion { start: 0, end: 60 }),
        },
    ]);
    rig.sync();
    let heard = rig.play_with(Command::PlayTimeline, 50);
    let pass = 60 * SAMPLES_PER_TICK;
    for (frame, &got) in heard[LATENCY + LIMITER_DELAY..].iter().enumerate() {
        let n = (frame % pass) as f64;
        let t = n / pass as f64;
        let want = 0.5 * t * (2. - t) * (std::f64::consts::TAU * 440. * n / f64::from(RATE)).cos();
        assert!(
            (f64::from(got) - want).abs() < 1e-4,
            "{frame}: {got} vs {want}"
        );
    }
}

#[test]
fn live_takeover_and_return_keep_pending_fader_and_send_values() {
    use crate::model::{LanePoint, LaneTarget, SendTap};
    for (send, blocks) in [(false, 16), (true, 24)] {
        let Some(mut rig) = Rig::start(64, 50., a4_all_bar()) else {
            return;
        };
        rig.add_delay(StripRef::Track { track: TRACK });
        let clip = rig.handle.view().session.project.tracks[0].clips[0].id;
        let target = if send {
            let done = rig.submit(vec![Command::AddBus { name: "Cue".into() }]);
            let Created::Bus(bus) = done.created[0] else {
                panic!()
            };
            rig.submit(vec![
                Command::SetMix {
                    track: TRACK,
                    gain: Some(0.),
                    pan: None,
                    mute: None,
                    solo: None,
                },
                Command::SetSend {
                    track: TRACK,
                    bus,
                    level: Some(1.),
                },
                Command::SetSendTap {
                    track: TRACK,
                    bus,
                    tap: SendTap::Pre,
                },
            ]);
            LaneTarget::Send { bus }
        } else {
            LaneTarget::Volume
        };
        rig.submit(vec![
            Command::SetMeter { num: 1, den: 8 },
            Command::PlaceClip {
                clip,
                start: 0,
                len: 3840,
                offset: None,
            },
            Command::SetTimelineAutomation {
                track: TRACK,
                target,
                points: Some(vec![LanePoint {
                    tick: 0,
                    value: 0.,
                    curve: 0.,
                }]),
                enabled: None,
                mode: None,
            },
        ]);
        rig.sync();
        assert_eq!(
            first_sound(&rig.play_with(Command::PlayTimeline, blocks)),
            None
        );
        if send {
            // A replacement plan must inherit the values for audio in flight.
            rig.submit(vec![Command::SetMasterGain { gain: 0.5 }]);
            rig.sync();
        }
        let start = rig.song;
        rig.submit(vec![Command::LaunchClip { clip }]);
        let live = rig.run(10);
        let edge = LATENCY + LIMITER_DELAY;
        // Launch is rounded up to the next tick, even between blocks.
        let attack = start.next_multiple_of(SAMPLES_PER_TICK) - start;
        assert_eq!(first_sound(&live), Some(edge + attack), "{target:?}");
        assert_cosine(&live, edge + attack, if send { 0.25 } else { 0.5 });
        // Back to Timeline lands on a bar line inside a block.
        let bar = 480 * SAMPLES_PER_TICK;
        rig.run((bar - 192 * SAMPLES_PER_TICK - rig.song) / 64);
        rig.submit(vec![Command::BackToTimeline { track: TRACK }]);
        let edge = bar - rig.song + edge;
        let back = rig.run(edge / 64 + 8);
        assert!(
            back[edge - 2..edge].iter().any(|v| v.abs() > 0.01),
            "{target:?}"
        );
        assert_eq!(first_sound(&back[edge..]), None, "{target:?}");
    }
}
