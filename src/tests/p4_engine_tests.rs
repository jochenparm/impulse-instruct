use super::*;
use crate::engine::params::{Gestures, Parameters};
use crate::ui::instrument::plain_value;
use km_ipc::shm::{EV_NOTE_ON, EV_PARAM, Event};
use km_ipc::wire::{Edit, ParamInfo};

fn param(id: u32) -> ParamInfo {
    ParamInfo {
        id,
        min: -2.0,
        max: 2.0,
        ..Default::default()
    }
}

#[test]
fn knob_ranges_and_stepped_positions_use_plugin_units() {
    let mut p = param(1);
    assert_eq!(plain_value(&p, 0.125), -1.5);
    p.steps = 4;
    assert_eq!(plain_value(&p, 0.1), -2.0);
    assert_eq!(plain_value(&p, 0.2), -1.0);
    assert_eq!(plain_value(&p, 1.0), 2.0);
}

#[test]
fn controls_coalesce_without_overwriting_notes_or_losing_a_full_block() {
    let bank = Parameters::new(SINE.into(), vec![param(3), param(1), param(1)]);
    assert_eq!(bank.info.len(), 2);
    assert!(!bank.preview(2, 0.0));
    assert!(!bank.preview(1, f64::NAN));
    assert!(!bank.preview(1, -3.0));
    assert!(bank.preview(1, 0.2));
    assert!(bank.preview(1, 0.6));
    assert!(bank.preview(3, -1.0));
    let note = Event {
        kind: EV_NOTE_ON,
        offset: 13,
        ..Default::default()
    };
    let mut events = Vec::with_capacity(2);
    events.extend([note; 2]);
    bank.drain(&mut events);
    assert_eq!(events, [note; 2]);
    events.pop();
    bank.drain(&mut events);
    assert_eq!(
        events,
        [
            Event {
                kind: EV_PARAM,
                id: 1,
                value: 0.6,
                ..Default::default()
            },
            note
        ]
    );
    events.clear();
    bank.drain(&mut events);
    assert_eq!(
        events,
        [Event {
            kind: EV_PARAM,
            id: 3,
            value: -1.0,
            ..Default::default()
        }]
    );
    events.clear();
    bank.drain(&mut events);
    assert!(events.is_empty());
}

#[test]
fn editor_gestures_finish_once_on_end_quiet_or_window_close() {
    let now = Instant::now();
    let mut g = Gestures::default();
    let mut out = Vec::new();
    assert_eq!(g.edit(1, Edit::Begin, Some(0.1), now), None);
    assert_eq!(g.edit(1, Edit::Value(0.2), Some(0.1), now), None);
    assert_eq!(g.edit(1, Edit::Value(0.5), Some(0.2), now), None);
    assert_eq!(g.edit(2, Edit::Value(0.9), Some(0.1), now), None);
    g.finish(now, false, &mut out);
    assert!(out.is_empty());
    g.finish(now + Duration::from_secs(1), false, &mut out);
    assert_eq!(out, [(2, Some(0.1), 0.9)]);
    assert_eq!(
        g.edit(1, Edit::End, Some(0.1), now),
        Some((1, Some(0.1), 0.5))
    );
    assert_eq!(g.edit(1, Edit::End, Some(0.1), now), None);
    g.edit(3, Edit::Begin, Some(0.1), now);
    g.edit(3, Edit::Value(1.0), Some(0.1), now);
    g.finish(now, true, &mut out);
    assert_eq!(out, [(2, Some(0.1), 0.9), (3, Some(0.1), 1.0)]);
}

#[test]
fn history_move_retires_held_gestures_until_release_or_a_fresh_press() {
    let mut g = Gestures::default();
    let now = Instant::now();
    g.edit(1, Edit::Begin, Some(0.1), now);
    g.cursor_moved([(2, Edit::Begin), (2, Edit::Value(0.3))].into_iter());
    for id in [1, 2] {
        g.edit(id, Edit::Value(0.8), Some(0.2), now);
        assert_eq!(g.edit(id, Edit::End, None, now), None);
    }
    g.cursor_moved([(1, Edit::Begin)].into_iter());
    g.edit(1, Edit::Begin, Some(0.2), now);
    g.edit(1, Edit::Value(0.8), None, now);
    assert_eq!(g.edit(1, Edit::End, None, now), Some((1, Some(0.2), 0.8)));
}

#[test]
fn a_value_is_only_assumed_until_the_host_sends_one() {
    let assumed = ParamInfo {
        assumed: true,
        ..param(1)
    };
    let bank = Parameters::new(SINE.into(), vec![assumed, param(2)]);
    assert!(bank.assumed(1));
    assert!(!bank.assumed(2));
    assert!(!bank.assumed(3));
    assert!(bank.preview(1, 0.5));
    assert!(!bank.assumed(1));
}

fn set_param(id: u32, value: f64) -> Command {
    Command::SetParam {
        track: TRACK,
        plugin: SINE.into(),
        id,
        value,
    }
}

pub(super) fn wait_gain(rig: &mut Rig, gain: f64) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        rig.run(2);
        let params = rig.supervisor.params(TRACK).unwrap();
        if params
            .iter()
            .any(|p| p.id == 1 && (p.value - gain).abs() < 1e-8)
        {
            return;
        }
        assert!(Instant::now() < until, "gain never reached {gain}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_unknown_native_start_does_not_copy_the_edited_bank_into_undo() {
    for previous in [None, Some(12.0)] {
        let (handle, insert, _, _) = p19::conducted_with(Box::new(|_| true));
        let instrument = |value| Command::SetParam {
            track: TRACK,
            plugin: "clap:synth".into(),
            id: 9,
            value,
        };
        let effect = |value| Command::SetInsertParam {
            insert,
            id: 1,
            value,
        };
        if let Some(value) = previous {
            p19::send(&handle, vec![instrument(value), effect(value)]).unwrap();
        }
        let values = || {
            let view = handle.view();
            let project = &view.session.project;
            (
                project.instrument(TRACK).unwrap().params.get(&9).copied(),
                project.insert(insert).unwrap().2.params.get(&1).copied(),
            )
        };
        // The helper has already published the new values in both banks.
        let wait = Duration::from_secs(5);
        handle.native_edit(&handle.view(), "Gain".into(), instrument(25.0), None);
        handle.native_edit(&handle.view(), "Mix".into(), effect(50.0), None);
        let landed = |reply: crossbeam_channel::Receiver<Option<String>>| {
            reply.recv_timeout(wait).unwrap().unwrap()
        };
        assert_eq!(landed(handle.undo()), "Mix");
        assert_eq!(values(), (Some(25.0), previous));
        assert_eq!(landed(handle.undo()), "Gain");
        assert_eq!(values(), (previous, previous));
        assert_eq!(landed(handle.redo()), "Gain");
        assert_eq!(landed(handle.redo()), "Mix");
        assert_eq!(values(), (Some(25.0), Some(50.0)));
    }
}

#[test]
fn live_knob_ride_commits_once_and_undo_restores_the_loaded_sound() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    rig.supervisor
        .set_state(TRACK, sine_state(0.27, 0.0))
        .unwrap();
    let log_len = rig.handle.view().log.len();
    let bank = rig.handle.shared().controls(TRACK, SINE).unwrap();
    assert_eq!(bank.get(1).unwrap().value, 0.27);
    bank.preview(1, 0.4);
    bank.preview(1, 0.65);
    wait_gain(&mut rig, 0.65);
    assert_eq!(rig.handle.view().log.len(), log_len);
    rig.submit(vec![set_param(1, 0.65)]);
    assert_eq!(rig.handle.view().log.len(), log_len + 1);
    assert_eq!(rig.handle.undo().recv().unwrap().as_deref(), Some("test"));
    wait_gain(&mut rig, 0.27);
    assert_eq!(rig.handle.redo().recv().unwrap().as_deref(), Some("test"));
    wait_gain(&mut rig, 0.65);
    let tx = Transaction {
        author: Author::User,
        label: "invalid".into(),
        at: At::Now,
        cmds: vec![set_param(1, 0.5), set_param(99, 0.4)],
    };
    assert!(rig.handle.submit(tx).recv().unwrap().is_err());
    assert_eq!(
        rig.handle
            .view()
            .session
            .project
            .track(TRACK)
            .unwrap()
            .instrument
            .as_ref()
            .unwrap()
            .params[&1],
        0.65
    );
}

#[test]
fn a_running_strip_reacts_to_gain_and_pan_without_reloading() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let pid = rig.strip().pid;
    rig.play(4);
    rig.submit(vec![Command::SetMix {
        track: TRACK,
        gain: Some(0.5),
        pan: Some(1.0),
        mute: None,
        solo: None,
    }]);
    // The supervisor publishes its updated mix plan before replying.
    rig.supervisor.params(TRACK).unwrap();
    rig.run(4);
    let mut out = vec![0.0; rig.frames * 2];
    rig.engine.process(&mut out, 2, Duration::ZERO);
    let [mut left, mut right] = [0.0_f32; 2];
    for &[l, r] in out.as_chunks::<2>().0 {
        left = left.max(l.abs());
        right = right.max(r.abs());
    }
    assert_eq!(left, 0.0);
    assert!((right - 0.25).abs() < 1e-3, "right-channel peak {right}");
    assert_eq!(rig.strip().pid, pid);
}

#[test]
fn a_parameter_lock_blocks_agent_edits_and_replacement_until_the_user_removes_it() {
    use crate::command::Refusal;
    use crate::model::LockTarget;
    let Some(rig) = Rig::start(128, 50.0, vec![]) else {
        return;
    };
    let lock = LockTarget::Param {
        track: TRACK,
        id: 1,
    };
    rig.submit(vec![Command::Lock { target: lock }]);
    let as_agent = |cmd| {
        rig.handle
            .submit(Transaction {
                author: Author::Agent("Producer".into()),
                label: "Compose".into(),
                at: At::Now,
                cmds: vec![cmd],
            })
            .recv()
            .unwrap()
    };
    for cmd in [
        set_param(1, 0.4),
        Command::SetInstrument {
            track: TRACK,
            plugin: None,
        },
        Command::RemoveTrack { track: TRACK },
    ] {
        assert_eq!(as_agent(cmd).unwrap_err(), Refusal::Locked(lock));
    }
    assert!(matches!(
        as_agent(set_param(2, 0.5)),
        Err(Refusal::Invalid(_))
    ));
    rig.submit(vec![set_param(1, 0.4)]);
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    assert!(!rig.handle.view().session.project.is_locked(lock));
}
