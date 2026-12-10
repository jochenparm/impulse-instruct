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

fn first_sound(left: &[f32]) -> Option<usize> {
    left.iter().position(|s| *s != 0.0)
}

/// `left` from `at` on is a 440 Hz cosine from phase 0 of `amplitude`.
#[track_caller]
fn assert_cosine(left: &[f32], at: usize, amplitude: f64) {
    for (n, sample) in left[at..at + 400].iter().enumerate() {
        let want = amplitude * (std::f64::consts::TAU * 440.0 * n as f64 / f64::from(RATE)).cos();
        assert!(
            (f64::from(*sample) - want).abs() < 1e-4,
            "sample {n} after {at}: {sample} against {want}"
        );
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
fn automation_moves_an_insert_parameter_on_its_frame() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let clip = rig.handle.view().session.project.tracks[0].clips[0].id;
    let point = |tick, value| AutoPoint { tick, value };
    rig.submit(vec![Command::SetAutomation {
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
    let Some(mut rig) = Rig::start(128, crate::engine::DEADLINE, a4_all_bar()) else {
        return;
    };
    let delay = rig.add_delay(StripRef::Track { track: TRACK });
    let slot = supervisor::SlotKey::Insert { insert: delay };
    assert!(peak(&rig.play(BAR / 128)) > 0.4);
    let pid = rig.slot(slot).pid.unwrap();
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
