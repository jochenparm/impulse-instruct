use super::*;
use supervisor::{CaptureAt, SlotKey};

#[test]
fn checkpoint_waits_for_a_committed_knob_then_captures_the_live_preview() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let expected = |gain| [(slot, SINE.to_string(), sine_state(gain, 0.0))];
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sine_state(0.5, 0.0));
    let epoch = rig.handle.view().epoch();
    let revision = rig
        .submit(vec![Command::SetParam {
            track: TRACK,
            plugin: SINE.into(),
            id: 1,
            value: 0.75,
        }])
        .rev;
    let capture = |rig: &Rig| {
        rig.supervisor
            .capture_boundary(epoch, revision, CaptureAt::Checkpoint)
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .expect("the supervisor answered")
    };

    // No audio block has run since the conductor accepted the knob change.
    match capture(&rig) {
        Ok(snapshot) => assert_eq!(
            snapshot.states,
            expected(0.75),
            "checkpoint paired the new project revision with the old knob state"
        ),
        Err(why) => assert!(
            why.to_lowercase().contains("pending plugin parameter"),
            "{why}"
        ),
    }
    super::p4::wait_gain(&mut rig, 0.75);
    assert_eq!(capture(&rig).unwrap().states, expected(0.75));

    rig.handle
        .shared()
        .controls(TRACK, SINE)
        .unwrap()
        .preview(1, 0.375);
    super::p4::wait_gain(&mut rig, 0.375);
    assert_eq!(rig.handle.view().session.project.rev, revision);
    assert_eq!(capture(&rig).unwrap().states, expected(0.375));
}

#[test]
fn a_bypassed_instrument_keeps_its_patch_and_pending_controls_through_reopen() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let power = |bypass| Command::BypassInstrument {
        track: TRACK,
        plugin: SINE.into(),
        bypass,
    };
    let current = rig.handle.view();
    let original = current.session.project.instrument(TRACK).unwrap();
    let old = serde_json::to_value(original).unwrap();
    assert!(old.get("bypass").is_none());
    assert!(
        !serde_json::from_value::<crate::model::Instrument>(old)
            .unwrap()
            .bypass
    );
    rig.submit(vec![power(true)]);
    rig.sync();
    let rev = rig
        .submit(vec![Command::SetParam {
            track: TRACK,
            plugin: SINE.into(),
            id: 1,
            value: 0.75,
        }])
        .rev;
    let view = rig.handle.view();
    let instrument = view.session.project.instrument(TRACK).unwrap();
    assert_eq!(instrument.instance(), original.instance());
    assert!(instrument.bypass);
    let states = rig
        .supervisor
        .capture_boundary(view.epoch(), rev, CaptureAt::Checkpoint)
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .states;
    assert!(states.contains(&(
        SlotKey::Instrument { track: TRACK },
        SINE.into(),
        sine_state(0.5, 0.0)
    )));
    rig.open(view.session.clone(), states);
    assert!(
        rig.handle
            .view()
            .session
            .project
            .instrument(TRACK)
            .unwrap()
            .bypass
    );
    rig.submit(vec![power(false)]);
    super::p4::wait_gain(&mut rig, 0.75);
}

#[test]
fn a_standalone_sound_keeps_pending_knobs_on_a_bypassed_instrument_without_an_editor() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    rig.submit(vec![Command::BypassInstrument {
        track: TRACK,
        plugin: SINE.into(),
        bypass: true,
    }]);
    rig.sync();
    let view = rig.handle.view();
    let instance = view.session.project.instrument(TRACK).unwrap().instance();
    for (owner, gain) in [(Some((view.epoch(), &instance)), 0.75), (None, 0.375)] {
        let revision = rig
            .submit(vec![Command::SetParam {
                track: TRACK,
                plugin: SINE.into(),
                id: 1,
                value: gain,
            }])
            .rev;
        // A standalone sound carries no project overrides. Its bytes must be enough.
        let state = rig.supervisor.instrument_state(TRACK, SINE, owner).unwrap();
        assert_eq!(state, sine_state(gain, 0.0));
        assert_eq!(rig.handle.view().session.project.rev, revision);
        assert!(
            rig.handle
                .view()
                .session
                .project
                .instrument(TRACK)
                .unwrap()
                .bypass
        );
    }
}

#[test]
fn checkpoint_keeps_a_bypassed_sound_and_its_knob_value_on_resume_and_reopen() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let added = rig.submit(vec![Command::AddInsert {
        strip: StripRef::Master,
        plugin: DELAY.into(),
        at: None,
    }]);
    let [crate::command::Created::Insert(insert)] = added.created[..] else {
        panic!("expected an insert")
    };
    let slot = SlotKey::Insert { insert };
    rig.wait_for("the delay to run", |slots| {
        slots
            .iter()
            .any(|s| s.slot == slot && s.state == SlotState::Running)
    });
    let opaque = 0.625_f64.to_le_bytes().to_vec();
    rig.supervisor.slot_set_state(slot, opaque.clone()).unwrap();
    let bypass = |bypass| Command::BypassInsert { insert, bypass };
    rig.submit(vec![bypass(true)]);
    rig.sync();
    let revision = rig
        .submit(vec![Command::SetInsertParam {
            insert,
            id: 1,
            value: 0.25,
        }])
        .rev;
    let view = rig.handle.view();
    let pending = view.session.project.insert(insert).unwrap().2;
    assert!(pending.bypass);
    assert_eq!(pending.params[&1], 0.25);
    let captured = rig
        .supervisor
        .capture_boundary(view.epoch(), revision, CaptureAt::Checkpoint)
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(
        captured
            .states
            .contains(&(slot, DELAY.into(), opaque.clone()))
    );

    let resume = |rig: &mut Rig| {
        rig.submit(vec![bypass(false)]);
        let supervisor = rig.supervisor.clone();
        rig.wait_for("the unbypassed delay to apply the project knob", |_| {
            supervisor.slot_state(slot).unwrap() == 0.25_f64.to_le_bytes()
        });
    };
    resume(&mut rig);

    rig.open(view.session.clone(), captured.states);
    rig.sync();
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), opaque);
    resume(&mut rig);
}

#[test]
fn starting_a_plugin_does_not_store_an_older_knob_at_the_new_revision() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let (send, received) = crossbeam_channel::unbounded();
    rig.supervisor
        .before_load_with_sequence(move |session, states, _| {
            send.send((session.project.rev, states)).unwrap();
        });
    let add_effect = || Command::AddInsert {
        strip: StripRef::Master,
        plugin: DELAY.into(),
        at: None,
    };
    let changed = rig
        .submit(vec![
            Command::SetParam {
                track: TRACK,
                plugin: SINE.into(),
                id: 1,
                value: 0.75,
            },
            add_effect(),
        ])
        .rev;
    let (revision, states) = received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(revision, changed);
    assert!(
        !states.iter().any(|(key, ..)| *key == slot),
        "saved stale state: {states:?}"
    );

    super::p4::wait_gain(&mut rig, 0.75);
    let next = rig.submit(vec![add_effect()]).rev;
    let (revision, states) = received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(revision, next);
    assert!(states.contains(&(slot, SINE.into(), sine_state(0.75, 0.0))));
}
