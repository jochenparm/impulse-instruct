// Project files, the engine's side: every plugin state of a project out of
// the supervisor for saving, and into it when a project is opened.

use std::sync::Arc;

use km_ipc::wire::ParamInfo;

use super::*;
use crate::command::{Created, Refusal};
use crate::engine::params::Parameters;
use crate::engine::supervisor::{ListenPoint, SlotKey};
use crate::model::modulation::Shape;
use crate::model::{ModTarget, Modulator};

impl Rig {
    /// Add the test delay to `strip` and wait until it runs.
    fn insert_delay(&mut self, strip: StripRef) -> InsertId {
        self.insert_running(strip, DELAY)
    }

    /// Add the effect `plugin` to `strip` and wait until it runs.
    fn insert_running(&mut self, strip: StripRef, plugin: &str) -> InsertId {
        let done = self.submit(vec![Command::AddInsert {
            strip,
            plugin: plugin.into(),
            at: None,
        }]);
        let Some(Created::Insert(insert)) = done.created.first().copied() else {
            panic!("no insert created: {:?}", done.created);
        };
        let slot = SlotKey::Insert { insert };
        self.wait_for("the effect to run", |s| {
            s.iter()
                .any(|i| i.slot == slot && i.state == SlotState::Running)
        });
        insert
    }

    fn rev(&self) -> u64 {
        self.handle.view().session.project.rev
    }

    /// Open `session` with `states` in place of the project, as a project
    /// file would; the revision it got.
    pub(super) fn open(&self, session: Session, states: Vec<supervisor::Seed>) -> u64 {
        let opened = self.handle.open(session, states, Author::User, "Open");
        opened.recv_timeout(Duration::from_secs(5)).expect("opened")
    }
}

#[test]
fn a_saved_project_holds_every_plugin_state_of_its_revision() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let on_track = rig.insert_delay(StripRef::Track { track: TRACK });
    let done = rig.submit(vec![Command::AddBus {
        name: "Echo".into(),
    }]);
    let Some(Created::Bus(bus)) = done.created.first().copied() else {
        panic!("no bus created: {:?}", done.created);
    };
    let on_bus = rig.insert_delay(StripRef::Bus { bus });
    let on_master = rig.insert_delay(StripRef::Master);
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 1.0))
        .unwrap();

    let rev = rig.rev();
    let states = rig.supervisor.project_states(rev).unwrap();
    let slots: Vec<(SlotKey, &str)> = states.iter().map(|(k, p, _)| (*k, p.as_str())).collect();
    let instrument = SlotKey::Instrument { track: TRACK };
    let mut expected = vec![(instrument, SINE)];
    for insert in [on_track, on_bus, on_master] {
        expected.push((SlotKey::Insert { insert }, DELAY));
    }
    expected.sort();
    assert_eq!(slots, expected);
    let sine = states.iter().find(|(k, ..)| *k == instrument).unwrap();
    assert_eq!(sine.2, sine_state(0.25, 1.0));

    let moved = rig.supervisor.project_states(rev + 1).unwrap_err();
    assert!(moved.contains(&format!("revision {rev}")), "{moved}");
}

#[test]
fn redo_restores_an_insert_but_a_fresh_add_on_the_same_strip_starts_from_defaults() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let strip = StripRef::Track { track: TRACK };
    let insert = rig.insert_delay(strip);
    let slot = SlotKey::Insert { insert };
    let private = 0.25f64.to_le_bytes().to_vec();
    rig.supervisor
        .slot_set_state(slot, private.clone())
        .unwrap();
    let original = rig.handle.view();
    let effect = original.session.project.insert(insert).unwrap().2;
    let encoded = serde_json::to_value(effect).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({"id":insert,"plugin":DELAY,"bypass":false})
    );
    let decoded: crate::model::Insert = serde_json::from_value(encoded).unwrap();
    assert_eq!(*effect, decoded);
    assert_ne!(effect.instance(), decoded.instance());
    let wait = Duration::from_secs(5);
    let undo = |rig: &mut Rig| {
        assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
        rig.wait_for("the insert to unload", |slots| {
            slots.iter().all(|s| s.slot != slot)
        });
    };
    undo(&mut rig);
    assert!(rig.handle.redo().recv_timeout(wait).unwrap().is_some());
    rig.wait_for("the restored insert to run", |slots| {
        slots
            .iter()
            .any(|s| s.slot == slot && s.state == SlotState::Running)
    });
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), private);
    undo(&mut rig);
    assert_eq!(rig.insert_delay(strip), insert);
    assert_eq!(
        rig.supervisor.slot_state(slot).unwrap(),
        1.0f64.to_le_bytes()
    );
    assert!(
        rig.supervisor
            .states_for(&original.session.project)
            .unwrap()
            .contains(&(slot, DELAY.into(), private))
    );
}

#[test]
fn a_reused_insert_on_another_strip_starts_and_checkpoints_without_the_old_sound() {
    coalesced_insert_replacement(StripRef::Master);
}

#[test]
fn a_reused_insert_on_the_same_strip_replaces_the_helper_even_if_undo_was_not_observed() {
    coalesced_insert_replacement(StripRef::Track { track: TRACK });
}

fn coalesced_insert_replacement(destination: StripRef) {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let track = StripRef::Track { track: TRACK };
    let insert = rig.insert_delay(track);
    let slot = SlotKey::Insert { insert };
    let quiet = 0.25f64.to_le_bytes().to_vec();
    rig.supervisor.slot_set_state(slot, quiet.clone()).unwrap();
    let original = rig.handle.view();
    let old_pid = rig
        .supervisor
        .status()
        .iter()
        .find(|s| s.slot == slot)
        .unwrap()
        .pid;
    let target = conductor::InsertParamTarget {
        epoch: original.epoch(),
        strip: track,
        insert,
        instance: original
            .session
            .project
            .insert(insert)
            .unwrap()
            .2
            .instance(),
        bank: rig.handle.shared().insert_controls(insert).unwrap(),
    };
    let next_rev = original.session.project.rev + 1;
    let add = |strip| Command::AddInsert {
        strip,
        plugin: DELAY.into(),
        at: None,
    };
    let handle = rig.handle.clone();
    let (save, checkpoints) = crossbeam_channel::unbounded();
    let wait = Duration::from_secs(5);
    rig.supervisor.before_load(Arc::new(move |session, states| {
        if session.project.rev == next_rev {
            // Complete the replacement while the supervisor still sees the old insert.
            for _ in 0..2 {
                assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
            }
            let done = send(&handle, vec![add(destination)]).unwrap();
            assert_eq!(done.created, [Created::Insert(insert)]);
            assert!(handle.shared().insert_controls(insert).is_none());
            assert!(!target.preview(&handle, 1, 0.75));
            handle.finish_insert_param(target.clone(), 1, 0.75, 0.25, "gain".into());
            send(&handle, vec![Command::Stop]).unwrap();
            assert_eq!(handle.view().session.project.rev, done.rev);
        } else if session.project.rev > next_rev {
            save.send(states).unwrap();
        }
    }));
    rig.submit(vec![add(track)]);
    let states = checkpoints.recv_timeout(wait).unwrap();
    assert!(
        states.iter().all(|(key, _, _)| *key != slot),
        "checkpoint captured the replaced insert"
    );
    rig.wait_for("the new insert to have its own helper", |slots| {
        slots.iter().any(|s| {
            s.slot == slot
                && s.strip == destination
                && s.state == SlotState::Running
                && s.pid != old_pid
        })
    });
    assert_eq!(
        rig.supervisor.slot_state(slot).unwrap(),
        1.0f64.to_le_bytes()
    );
    // A bounce of the captured track project can still use its shelved state.
    let old = rig
        .supervisor
        .states_for(&original.session.project)
        .unwrap();
    assert!(old.contains(&(slot, DELAY.into(), quiet)));
}

#[test]
fn a_plugin_that_keeps_no_state_does_not_stop_a_save() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let plain = rig.insert_running(StripRef::Track { track: TRACK }, PLAIN);
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 1.0))
        .unwrap();
    let rev = rig.rev();
    // It starts from its defaults when the project is opened again.
    let states = rig.supervisor.project_states(rev).unwrap();
    let slots: Vec<SlotKey> = states.iter().map(|(k, ..)| *k).collect();
    assert_eq!(slots, [SlotKey::Instrument { track: TRACK }]);
    assert!(!slots.contains(&SlotKey::Insert { insert: plain }));
    let rev = rig.open(rig.handle.view().session.clone(), states.clone());
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), states);
}

#[test]
fn an_opened_project_sounds_from_its_saved_states_and_nothing_before() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 0.0))
        .unwrap();
    let saved_session = rig.handle.view().session.clone();
    let saved = rig.supervisor.project_states(rig.rev()).unwrap();

    // Played on: the same plugin in the same slot sounds otherwise now.
    rig.supervisor
        .set_state(TRACK, sine_state(0.75, 0.0))
        .unwrap();
    let rev = rig.open(saved_session.clone(), saved.clone());
    let now = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(now, saved, "the running sine took its saved state");
    let bar = rig.play(BAR / 128 + 1);
    let tone = &bar[BAR / 2..];
    assert!((peak(tone) - 0.25).abs() < 1e-3, "peak {}", peak(tone));

    // A project without states: the sine starts from its defaults.
    let rev = rig.open(saved_session.clone(), Vec::new());
    let fresh = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(
        fresh,
        [(instrument, SINE.to_string(), sine_state(0.5, 0.0))]
    );

    // A removed plugin's state stays with the project it was removed from.
    rig.supervisor
        .set_state(TRACK, sine_state(0.75, 0.0))
        .unwrap();
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    rig.wait_for("the sine to go", |s| s.is_empty());
    let rev = rig.open(saved_session, Vec::new());
    let reopened = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(
        reopened,
        [(instrument, SINE.to_string(), sine_state(0.5, 0.0))]
    );
}

#[test]
fn a_plugin_missing_here_keeps_its_saved_state() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    const MISSING: &str = "clap:somewhere.else";
    let instrument = SlotKey::Instrument { track: TRACK };
    // A project saved on a machine that has a plugin this one lacks.
    let mut session = rig.handle.view().session.clone();
    let track = std::sync::Arc::make_mut(&mut session.project.tracks[0]);
    track.instrument.as_mut().expect("the sine").plugin = MISSING.into();
    let saved = vec![(instrument, MISSING.to_string(), vec![1, 2, 3])];

    let rev = rig.open(session.clone(), saved.clone());
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), saved);
    assert_eq!(rig.supervisor.status()[0].state, SlotState::Failed);
    // Saved and opened again, it still has it.
    let rev = rig.open(session, rig.supervisor.project_states(rev).unwrap());
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), saved);
}

#[test]
fn a_copy_of_the_project_starts_from_its_own_states_only() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 0.0))
        .unwrap();
    let copy = rig.handle.view().session.clone();
    rig.submit(vec![Command::SetTempo { bpm: 90.0 }]);
    assert_eq!(
        rig.supervisor.states_for(&copy.project).unwrap(),
        [(instrument, SINE.to_string(), sine_state(0.25, 0.0))]
    );

    rig.open(copy.clone(), Vec::new());
    let refused = rig.supervisor.states_for(&copy.project).unwrap_err();
    assert!(refused.contains("another project was opened"), "{refused}");
}

#[test]
fn nothing_of_the_project_before_is_left_to_listen_to() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let loudest = |rig: &Rig| {
        let heard = rig.supervisor.listen(ListenPoint::Master, 1.0).unwrap();
        heard
            .frames
            .iter()
            .flatten()
            .fold(0.0f32, |m, s| m.max(s.abs()))
    };
    rig.play(BAR / 128);
    assert!(loudest(&rig) > 0.1);

    let session = rig.handle.view().session.clone();
    let rev = rig.open(session, Vec::new());
    rig.supervisor.project_states(rev).unwrap();
    assert_eq!(loudest(&rig), 0.0);
}

/// A conductor with a synth and an effect on track 0, whose
/// banks are published as the supervisor would.
fn conducted() -> (Handle, InsertId, Arc<Parameters>, Arc<Parameters>) {
    conducted_with(Box::new(|_| true))
}

pub(crate) fn conducted_with(
    known: conductor::Known,
) -> (Handle, InsertId, Arc<Parameters>, Arc<Parameters>) {
    let (handle, _ports, _) = conductor::spawn(Session::default(), known);
    let tx = Transaction {
        author: Author::User,
        label: "setup".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TRACK,
                plugin: Some("clap:synth".into()),
            },
            Command::AddInsert {
                strip: StripRef::Track { track: TRACK },
                plugin: "clap:fx".into(),
                at: None,
            },
        ],
    };
    let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
    let done = done.expect("the conductor answers").expect("it applies");
    let Some(Created::Insert(insert)) = done.created.last().copied() else {
        panic!("no insert: {:?}", done.created);
    };
    let param = |id, value| ParamInfo {
        id,
        min: 0.0,
        max: 100.0,
        value,
        automatable: true,
        ..ParamInfo::default()
    };
    let synth = Arc::new(Parameters::new("clap:synth".into(), vec![param(9, 25.0)]));
    let fx = Arc::new(Parameters::new("clap:fx".into(), vec![param(1, 50.0)]));
    let shared = handle.shared();
    shared.publish_controls(std::iter::once((TRACK, synth.clone())));
    shared.publish_insert_controls(
        &handle.view().session.project,
        std::iter::once((insert, fx.clone())),
    );
    (handle, insert, synth, fx)
}

pub(crate) fn send(handle: &Handle, cmds: Vec<Command>) -> Result<conductor::Done, Refusal> {
    let tx = Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds,
    };
    let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
    done.expect("the conductor answers")
}

#[test]
fn an_insert_added_during_a_bar_switch_is_one_instance_on_both_sides() {
    let (handle, _, _, _) = conducted();
    send(&handle, vec![Command::Play]).unwrap();
    handle.shared().clock.set(true, 1000.0);
    let queued = handle.submit(Transaction {
        author: Author::User,
        label: "Next tempo".into(),
        at: At::NextBar,
        cmds: vec![Command::SetTempo { bpm: 128.0 }],
    });
    send(&handle, vec![]).unwrap();
    handle.shared().clock.set(true, 3648.0);
    let switch = queued
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(switch.landing_bar, Some(3840));
    let created = send(
        &handle,
        vec![Command::AddInsert {
            strip: StripRef::Master,
            plugin: "clap:fx".into(),
            at: None,
        }],
    )
    .unwrap()
    .created;
    let [Created::Insert(id)] = created.as_slice() else {
        panic!("no insert");
    };
    let view = handle.view();
    let before = view.project_at(3648.0);
    let after = view.project_at(3840.0);
    assert_ne!(before.tempo.bpm, after.tempo.bpm);
    assert_eq!(
        before.insert(*id).unwrap().2.instance(),
        after.insert(*id).unwrap().2.instance()
    );
}

#[test]
fn an_insert_takes_values_only_from_its_own_plugins_controls() {
    let (handle, insert, _, _) = conducted();
    let other = Arc::new(Parameters::new(
        "clap:other".into(),
        vec![ParamInfo {
            id: 1,
            min: 0.0,
            max: 100.0,
            value: 50.0,
            ..ParamInfo::default()
        }],
    ));
    // The controls of another project's insert that had this id.
    handle.shared().publish_insert_controls(
        &handle.view().session.project,
        std::iter::once((insert, other)),
    );
    let set = Command::SetInsertParam {
        insert,
        id: 1,
        value: 10.0,
    };
    let refused = send(&handle, vec![set]).unwrap_err();
    assert!(refused.to_string().contains("not running"), "{refused}");
}

#[test]
fn a_queued_mixer_gesture_edits_only_its_original_running_insert() {
    // Hold one plugin lookup ahead of the release until the same slot has restarted.
    let wait = Duration::from_secs(5);
    let (resume, permit) = crossbeam_channel::bounded(1);
    let (handle, insert, _, bank) = conducted_with(Box::new(move |plugin| {
        if plugin == "missing" {
            permit.recv_timeout(wait).unwrap();
            return false;
        }
        true
    }));
    let target = conductor::InsertParamTarget {
        epoch: handle.view().epoch(),
        strip: StripRef::Track { track: TRACK },
        insert,
        instance: handle
            .view()
            .session
            .project
            .insert(insert)
            .unwrap()
            .2
            .instance(),
        bank: bank.clone(),
    };
    let gain = || {
        handle
            .view()
            .session
            .project
            .insert(insert)
            .unwrap()
            .2
            .params
            .get(&1)
            .copied()
    };
    let before = bank.value(0);
    assert!(target.preview(&handle, 1, 25.0));
    send(&handle, vec![Command::SetTempo { bpm: 100.0 }]).unwrap();
    handle.finish_insert_param(target.clone(), 1, 25.0, before, "gain".into());
    send(&handle, vec![Command::Stop]).unwrap();
    assert_eq!(gain(), Some(25.0));
    assert_eq!(
        handle.undo().recv_timeout(wait).unwrap().as_deref(),
        Some("Set gain")
    );
    assert_eq!(gain(), Some(before));

    assert!(target.preview(&handle, 1, 75.0));
    let rev = handle.view().session.project.rev;
    handle.user(
        "Lookup",
        Command::AddInsert {
            strip: StripRef::Master,
            plugin: "missing".into(),
            at: None,
        },
    );
    handle.finish_insert_param(target.clone(), 1, 75.0, before, "gain".into());
    let replacement = Arc::new(Parameters::new(bank.plugin.clone(), bank.info.clone()));
    handle.shared().publish_insert_controls(
        &handle.view().session.project,
        [(insert, replacement.clone())].into_iter(),
    );
    assert!(!target.preview(&handle, 1, 80.0));
    resume.send(()).unwrap();
    send(&handle, vec![Command::Stop]).unwrap();
    assert_eq!(handle.view().session.project.rev, rev);
    assert_eq!(gain(), Some(before));
    assert_eq!(replacement.value(0), before);
}

#[test]
fn an_opened_project_has_no_controls_until_its_plugins_run() {
    let (handle, insert, _, _) = conducted();
    let session = handle.view().session.clone();
    let opened = handle.open(session, Vec::new(), Author::User, "Open");
    opened.recv_timeout(Duration::from_secs(5)).expect("opened");
    let shared = handle.shared();
    assert!(shared.controls(TRACK, "clap:synth").is_none());
    assert!(shared.insert_controls(insert).is_none());
}

#[test]
fn a_modulated_parameter_keeps_its_knob_in_the_project() {
    let (handle, insert, synth, _) = conducted();
    // Turned by hand to 30 and not saved as an edit yet; 40 on the effect.
    assert!(synth.preview(9, 30.0));
    send(
        &handle,
        vec![Command::SetInsertParam {
            insert,
            id: 1,
            value: 40.0,
        }],
    )
    .unwrap();
    let lfo = Modulator {
        shape: Shape::Triangle,
        max: 100.0,
        ..Modulator::default()
    };
    let modulate = |insert, id| Command::SetModulator {
        track: TRACK,
        target: ModTarget::Param { insert, id },
        modulator: Some(lfo.clone()),
    };
    send(&handle, vec![modulate(None, 9), modulate(Some(insert), 1)]).unwrap();

    let view = handle.view();
    let project = &view.session.project;
    let synth_params = &project
        .track(TRACK)
        .unwrap()
        .instrument
        .as_ref()
        .unwrap()
        .params;
    assert_eq!(synth_params.get(&9), Some(&30.0));
    let (_, _, fx) = project.insert(insert).unwrap();
    let undone = handle.undo().recv_timeout(Duration::from_secs(5));
    assert!(undone.unwrap().is_some());
    let view = handle.view();
    let instrument = view
        .session
        .project
        .track(TRACK)
        .unwrap()
        .instrument
        .clone();
    assert_eq!(
        instrument.unwrap().params.get(&9),
        Some(&30.0),
        "undone, the knob stays where it is"
    );
    assert_eq!(
        fx.params.get(&1),
        Some(&40.0),
        "a knob in the project stays"
    );
}

#[test]
fn a_saved_project_keeps_the_state_of_an_insert_that_does_not_run() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let insert = rig.insert_delay(StripRef::Track { track: TRACK });
    let slot = SlotKey::Insert { insert };
    // The delay's state is its gain.
    let quiet = 0.375f64.to_le_bytes().to_vec();
    rig.supervisor.slot_set_state(slot, quiet.clone()).unwrap();
    // Without an instrument the track's insert has nothing to process.
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    rig.wait_for("the plugins to stop", |s| s.is_empty());
    let states = rig.supervisor.project_states(rig.rev()).unwrap();
    assert_eq!(states, [(slot, DELAY.to_string(), quiet)]);
}

#[test]
fn a_saved_state_the_plugin_refuses_is_kept_and_the_plugin_does_not_run() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    let session = rig.handle.view().session.clone();
    let refused = vec![(instrument, SINE.to_string(), vec![9, 9, 9])];
    let rev = rig.open(session, refused.clone());
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), refused);
    let status = rig.supervisor.status();
    assert_eq!(status[0].state, SlotState::Failed);
    let why = status[0].message.as_deref().unwrap_or_default();
    assert!(why.contains("did not take its saved state"), "{why}");
}

#[test]
fn a_sound_for_a_project_that_went_does_not_reach_the_one_opened() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let quiet = sine_state(0.25, 0.0);
    let before = rig.handle.view().epoch();
    let session = rig.handle.view().session.clone();
    let now = rig.open(session, Vec::new());
    let stale = rig
        .supervisor
        .set_state_for(TRACK, SINE, quiet.clone(), Some(before));
    assert_eq!(stale.unwrap_err(), crate::conductor::REPLACED);
    let load = rig
        .supervisor
        .load_preset_for(TRACK, SINE, "x", Some(before));
    assert_eq!(load.unwrap_err(), crate::conductor::REPLACED);
    rig.supervisor
        .set_state_for(TRACK, SINE, quiet, Some(now))
        .unwrap();
}

#[test]
fn a_state_read_requires_the_original_project_and_instrument_allocation() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let before = rig.handle.view();
    let instance = before.session.project.instrument(TRACK).unwrap().instance();
    let capture = |epoch, instance| {
        rig.supervisor
            .instrument_state(TRACK, SINE, Some((epoch, instance)))
    };
    let loud = capture(before.epoch(), &instance).unwrap();
    let quiet = sine_state(0.25, 0.0);
    assert_ne!(loud, quiet);

    let now = rig.open(
        before.session.clone(),
        vec![(
            SlotKey::Instrument { track: TRACK },
            SINE.into(),
            quiet.clone(),
        )],
    );
    assert!(capture(before.epoch(), &instance).is_err());
    assert_eq!(capture(now, &instance).unwrap(), quiet);

    rig.submit(vec![
        Command::SetInstrument {
            track: TRACK,
            plugin: None,
        },
        Command::SetInstrument {
            track: TRACK,
            plugin: Some(SINE.into()),
        },
    ]);
    let current = rig
        .handle
        .view()
        .session
        .project
        .instrument(TRACK)
        .unwrap()
        .instance();
    assert_ne!(current, instance);
    assert!(capture(now, &instance).is_err());
    assert_eq!(capture(now, &current).unwrap(), loud);
}

#[test]
fn the_session_is_kept_before_a_plugin_starts() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (record, status) = (seen.clone(), rig.supervisor.clone());
    rig.supervisor.before_load(Arc::new(move |session, states| {
        let running = status.status().len();
        let tracks = session.project.tracks.len();
        record.lock().unwrap().push((tracks, running, states));
    }));
    let done = rig.submit(vec![Command::AddTrack {
        name: "Second".into(),
        role: None,
    }]);
    let Some(Created::Track(second)) = done.created.first().copied() else {
        panic!("no track: {:?}", done.created);
    };
    rig.submit(vec![Command::SetInstrument {
        track: second,
        plugin: Some(SINE.into()),
    }]);
    rig.wait_for("both sines to run", |s| {
        s.iter().filter(|i| i.state == SlotState::Running).count() == 2
    });
    let seen = seen.lock().unwrap();
    let (tracks, running, states) = seen.first().expect("a checkpoint");
    assert_eq!(
        (*tracks, *running),
        (2, 1),
        "taken before the second started"
    );
    let first = SlotKey::Instrument { track: TRACK };
    assert!(
        states
            .iter()
            .any(|(slot, plugin, _)| *slot == first && plugin == SINE)
    );
}

#[test]
fn sound_fed_to_a_track_stops_when_another_project_opens() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let before = rig.supervisor.epoch();
    let input = rig
        .supervisor
        .pcm_input_in(Some(before), TrackId(7))
        .unwrap();
    assert!(!input.retired());
    let session = rig.handle.view().session.clone();
    let rev = rig.open(session, Vec::new());
    rig.supervisor.project_states(rev).unwrap();
    assert!(input.retired());
    // A line still meant for the project before gets no new input.
    let late = rig.supervisor.pcm_input_in(Some(before), TrackId(7));
    assert_eq!(late.err().as_deref(), Some(crate::conductor::REPLACED));
    assert!(rig.supervisor.pcm_input_in(Some(rev), TrackId(7)).is_ok());
}

#[test]
fn a_plugin_the_scan_finds_later_starts_with_its_saved_state() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    let session = rig.handle.view().session.clone();
    let known = rig.registry.list();
    // A project opened before the scan has found its instrument.
    let without: Vec<_> = known.iter().filter(|e| e.key != SINE).cloned().collect();
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    rig.wait_for("the sine to go", |s| s.is_empty());
    rig.registry.set(without);
    let saved = vec![(instrument, SINE.to_string(), sine_state(0.25, 0.0))];
    let rev = rig.open(session, saved.clone());
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), saved);
    assert_eq!(rig.supervisor.status()[0].state, SlotState::Failed);

    rig.registry.set(known.to_vec());
    rig.wait_for("the sine to start", |s| {
        s.iter()
            .any(|i| i.slot == instrument && i.state == SlotState::Running)
    });
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), saved);
}

#[test]
fn a_state_loaded_on_request_counts_as_a_change_and_an_opened_one_does_not() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    let start = rig.supervisor.state_changes();
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 0.0))
        .unwrap();
    let set = rig.supervisor.state_changes();
    assert!(set > start, "a state set on request");
    let presets = rig.supervisor.slot_presets(instrument).unwrap();
    let quiet = presets.iter().find(|p| p.name == "Quiet").expect("Quiet");
    rig.supervisor
        .slot_load_preset(instrument, &quiet.id)
        .unwrap();
    // The supervisor takes what the plugin said about the preset too.
    rig.sync();
    let loaded = rig.supervisor.state_changes();
    assert!(loaded > set, "a preset loaded");

    // Opened from defaults (the sine starts again), then with a saved state
    // (the running sine takes it): the supervisor's own loads.
    let session = rig.handle.view().session.clone();
    rig.open(session.clone(), Vec::new());
    let saved = vec![(instrument, SINE.to_string(), sine_state(0.75, 0.0))];
    let rev = rig.open(session, saved.clone());
    rig.wait_for("the sine to run", |s| {
        s.iter()
            .any(|i| i.slot == instrument && i.state == SlotState::Running)
    });
    assert_eq!(rig.supervisor.project_states(rev).unwrap(), saved);
    assert_eq!(
        rig.supervisor.project_states_last_known(rev).unwrap(),
        saved
    );
    rig.sync();
    assert_eq!(rig.supervisor.state_changes(), loaded);
}

#[test]
fn a_reported_change_counts_once_settled_and_only_when_the_state_differs() {
    use crate::engine::supervisor::reported_change_counts as counts;
    use std::time::Duration;
    let (old, new) = (&b"old"[..], &b"new"[..]);
    let (settling, settled) = (Duration::from_secs(1), Duration::from_secs(5));
    // Long after a load, or never loaded by the supervisor: a new state counts.
    assert!(counts(Some(settled), Some(old), new));
    assert!(counts(None, Some(old), new));
    assert!(counts(None, None, new), "a first state");
    // The same bytes, or nothing, again: a plugin that only says so.
    assert!(!counts(Some(settled), Some(old), old));
    assert!(!counts(None, None, &[]));
    // Settling after a load, whatever it writes back.
    assert!(!counts(Some(settling), Some(old), new));
    assert!(!counts(Some(Duration::ZERO), None, new));
}

#[test]
fn a_capture_for_something_else_leaves_a_reported_change_to_the_quiet_check() {
    use crate::engine::supervisor::{after_capture, reported_change_counts as counts};
    use std::time::Instant;
    let (old, new) = (b"old".to_vec(), b"new".to_vec());
    let reported = Some(Instant::now());
    // A bounce or a kept sound takes the state while a report waits: the
    // state from before the report stays the one the change is judged by.
    let (saved, waiting) = after_capture(Some(old.clone()), reported, &new, false);
    assert_eq!((saved.as_deref(), waiting), (Some(&old[..]), reported));
    assert!(counts(None, saved.as_deref(), &new), "still a change");
    // The quiet check (or a save) settles it.
    let settled = after_capture(saved, waiting, &new, true);
    assert_eq!(settled, (Some(new.clone()), None));
    // With nothing reported, any capture is the last known state.
    assert_eq!(
        after_capture(Some(old), None, &new, false),
        (Some(new), None)
    );
    assert_eq!(after_capture(None, None, &[], true), (None, None));
}

/// Going back through the history: the test instrument takes the state of
/// the step, the same state again changes nothing, and none of it is a
/// change of the project.
#[test]
fn a_history_step_gives_only_the_plugins_whose_state_differs_and_is_no_change() {
    use crate::engine::supervisor::Restored;
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let epoch = rig.handle.view().epoch();
    let changes = rig.supervisor.state_changes();
    let quiet = sine_state(0.25, 0.0);
    let step = vec![(slot, SINE.to_string(), quiet.clone())];

    let restored = rig.supervisor.restore_states(epoch, step.clone()).unwrap();
    assert_eq!(
        restored,
        Restored {
            set: vec![slot],
            skipped: Vec::new()
        }
    );
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), quiet);
    assert_eq!(rig.supervisor.params(TRACK).unwrap()[0].value, 0.25);
    let bar = rig.play(BAR / 128);
    assert!((peak(&bar) - 0.25).abs() < 1e-3, "peak {}", peak(&bar));
    assert_eq!(
        rig.supervisor.restore_states(epoch, step).unwrap(),
        Restored::default()
    );

    let elsewhere = vec![
        (slot, DELAY.to_string(), quiet.clone()),
        (
            SlotKey::Instrument { track: TrackId(9) },
            SINE.to_string(),
            quiet.clone(),
        ),
    ];
    let skipped = rig
        .supervisor
        .restore_states(epoch, elsewhere)
        .unwrap()
        .skipped;
    let why: Vec<&str> = skipped.iter().map(|(_, why)| why.as_str()).collect();
    assert_eq!(
        why,
        [
            &format!("it plays {SINE} now, not {DELAY}"),
            "it does not run"
        ]
    );
    assert_eq!(
        rig.supervisor.state_changes(),
        changes,
        "a history step is no change"
    );

    let later = vec![(slot, SINE.to_string(), sine_state(0.5, 0.0))];
    let refused = rig.supervisor.restore_states(epoch + 1, later);
    assert_eq!(refused, Err(crate::conductor::REPLACED.into()));
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), quiet);
}

#[test]
fn a_history_move_restores_a_dormant_insert_when_it_next_wakes() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let (writer, _events) = crossbeam_channel::unbounded();
    rig.handle.attach_journal(writer);
    rig.handle.sound_engine(rig.supervisor.engine_instance());
    let conductor = rig.handle.clone();
    rig.supervisor
        .on_settled(Arc::new(move |event| conductor.settled_sound(event)));

    let insert = rig.insert_delay(StripRef::Track { track: TRACK });
    let slot = SlotKey::Insert { insert };
    let quiet = 0.25f64.to_le_bytes().to_vec();
    let loud = 0.75f64.to_le_bytes().to_vec();
    let instrument = |plugin| Command::SetInstrument {
        track: TRACK,
        plugin,
    };
    let running = |slots: &[StripInfo]| {
        slots
            .iter()
            .any(|s| s.slot == slot && s.state == SlotState::Running)
    };
    let dormant = |slots: &[StripInfo]| slots.iter().all(|s| s.slot != slot);

    rig.supervisor.slot_set_state(slot, quiet.clone()).unwrap();
    rig.submit(vec![instrument(None)]);
    rig.wait_for("the quiet insert to go dormant", dormant);
    let destination = rig.handle.view().current_step;

    rig.submit(vec![instrument(Some(SINE.into()))]);
    rig.wait_for("the quiet insert to wake", running);
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet);
    rig.supervisor.slot_set_state(slot, loud.clone()).unwrap();
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), loud);

    assert!(
        rig.handle
            .go_to(destination)
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_some()
    );
    rig.wait_for("the restored track's insert to go dormant", dormant);
    let landed = rig.handle.view();
    assert_eq!(landed.current_step, destination);
    assert!(
        landed
            .restored_sounds
            .as_ref()
            .unwrap()
            .seeds_for(&landed.session.project)
            .contains(&(slot, DELAY.into(), quiet.clone()))
    );

    rig.submit(vec![instrument(Some(SINE.into()))]);
    rig.wait_for("the restored insert to wake", running);
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet);
}

#[test]
fn a_history_move_keeps_the_factory_patch_of_a_newly_dormant_insert() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let (writer, _events) = crossbeam_channel::unbounded();
    rig.handle.attach_journal(writer);
    rig.handle.sound_engine(rig.supervisor.engine_instance());
    let conductor = rig.handle.clone();
    rig.supervisor
        .on_settled(Arc::new(move |event| conductor.settled_sound(event)));

    // The destination owns the insert, but it has never had a running helper.
    let strip = StripRef::Track { track: TRACK };
    let done = rig.submit(vec![
        Command::SetInstrument {
            track: TRACK,
            plugin: None,
        },
        Command::AddInsert {
            strip,
            plugin: DELAY.into(),
            at: None,
        },
    ]);
    let Some(Created::Insert(insert)) = done.created.first().copied() else {
        panic!("no insert created: {:?}", done.created);
    };
    let slot = SlotKey::Insert { insert };
    let destination = rig.handle.view().current_step;

    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: Some(SINE.into()),
    }]);
    rig.wait_for("the insert's first launch", |slots| {
        slots
            .iter()
            .any(|s| s.slot == slot && s.state == SlotState::Running)
    });
    let factory = rig.supervisor.slot_state(slot).unwrap();
    assert_eq!(factory, 1.0f64.to_le_bytes());
    rig.supervisor
        .slot_set_state(slot, 0.75f64.to_le_bytes().to_vec())
        .unwrap();

    assert!(
        rig.handle
            .go_to(destination)
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_some()
    );
    rig.wait_for("the insert to go dormant", |slots| {
        slots.iter().all(|s| s.slot != slot)
    });
    let landed = rig.handle.view();
    assert_eq!(landed.current_step, destination);
    assert!(
        landed
            .restored_sounds
            .as_ref()
            .unwrap()
            .seeds_for(&landed.session.project)
            .iter()
            .all(|(key, _, _)| *key != slot),
        "the destination predates the first settled insert patch"
    );
    assert_eq!(
        rig.supervisor.last_known_states(rig.rev()).unwrap(),
        [(slot, DELAY.into(), factory)]
    );
}

#[test]
fn a_history_move_restores_the_live_instrument_after_a_controller_ride() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let (writer, _events) = crossbeam_channel::unbounded();
    rig.handle.attach_journal(writer);
    rig.handle.sound_engine(rig.supervisor.engine_instance());

    let slot = SlotKey::Instrument { track: TRACK };
    let quiet = (slot, SINE.to_string(), sine_state(0.25, 0.0));
    let session = rig.handle.view().session.clone();
    rig.open(session, vec![quiet.clone()]);
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet.2);
    let destination = rig.handle.view().current_step;

    rig.submit(vec![Command::RenameTrack {
        track: TRACK,
        name: "Departing".into(),
    }]);
    // The MIDI input thread delivers a matched CC through this same bank.
    assert!(
        rig.handle
            .shared()
            .controls(TRACK, SINE)
            .unwrap()
            .ride(1, 127)
    );
    super::p4::wait_gain(&mut rig, 1.0);
    {
        let captured = rig.boundary(supervisor::CaptureAt::CursorMove);
        assert!(captured.unavailable.is_empty());
        assert_eq!(captured.states, [(slot, SINE.into(), sine_state(1.0, 0.0))]);
    }

    assert!(
        rig.handle
            .go_to(destination)
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_some()
    );
    rig.sync();
    let landed = rig.handle.view();
    assert_eq!(landed.current_step, destination);
    assert_eq!(
        landed
            .restored_sounds
            .as_ref()
            .unwrap()
            .seeds_for(&landed.session.project)
            .as_slice(),
        std::slice::from_ref(&quiet)
    );
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet.2);
}

#[test]
fn a_state_is_given_again_while_a_change_the_plugin_reported_is_pending() {
    use crate::engine::supervisor::needs_state;
    use std::time::Instant;
    let (old, new) = (&b"old"[..], &b"new"[..]);
    assert!(!needs_state(Some(old), None, old), "the plugin has it");
    assert!(needs_state(Some(old), None, new));
    assert!(needs_state(None, None, old));
    // The plugin reported a change that has not settled: what it has now
    // is not `saved`.
    assert!(needs_state(Some(old), Some(Instant::now()), old));
}

#[test]
fn the_journals_read_of_the_states_captures_nothing() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 0.0))
        .unwrap();
    let rev = rig.rev();
    let known = vec![(instrument, SINE.to_string(), sine_state(0.25, 0.0))];
    assert_eq!(rig.supervisor.last_known_states(rev).unwrap(), known);

    // The sound moves without a command, as a knob in the plugin's window
    // does: a change the supervisor has not captured yet.
    let bank = rig.handle.shared().controls(TRACK, SINE).unwrap();
    bank.preview(1, 0.5);
    super::p4::wait_gain(&mut rig, 0.5);
    let changes = rig.supervisor.state_changes();
    for _ in 0..2 {
        assert_eq!(
            rig.supervisor.last_known_states(rev).unwrap(),
            known,
            "the journal's read captured the plugin"
        );
    }
    assert_eq!(rig.supervisor.state_changes(), changes);

    // A save's capture takes the new sound; from then on it is known.
    let saved = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(
        saved,
        vec![(instrument, SINE.to_string(), sine_state(0.5, 0.0))]
    );
    assert_eq!(rig.supervisor.last_known_states(rev).unwrap(), saved);
    assert!(rig.supervisor.last_known_states(rev + 1).is_err());
}

fn settled_events(engine: &Supervisor) -> crossbeam_channel::Receiver<supervisor::SettledState> {
    let (events, rx) = crossbeam_channel::unbounded();
    engine.on_settled(Arc::new(move |event| {
        let _ = events.send(event);
    }));
    rx
}

#[test]
fn two_sound_edits_at_one_revision_deliver_both_states_to_a_late_reader() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let events = settled_events(&rig.supervisor);
    let view = rig.handle.view();
    let states = [sine_state(0.25, 1.0), sine_state(0.75, 0.0)];
    // The consumer gets no chance to read until both edits have completed.
    for state in &states {
        rig.supervisor.set_state(TRACK, state.clone()).unwrap();
    }
    let [first, second] = states.map(|bytes| {
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.bytes, Some(bytes));
        assert_eq!(event.epoch, view.epoch());
        assert_eq!(event.revision, view.session.project.rev);
        assert_eq!(event.engine_instance, rig.supervisor.engine_instance());
        assert_eq!(event.slot, SlotKey::Instrument { track: TRACK });
        assert_eq!(event.plugin, SINE);
        event
    });
    assert!(first.sequence < second.sequence);
    assert_eq!(first.slot_instance, second.slot_instance);
    assert_eq!(rig.rev(), view.session.project.rev);
}

#[test]
fn an_empty_load_publishes_the_sound_the_helper_actually_kept() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let sound = sine_state(0.375, 0.0);
    rig.supervisor.set_state(TRACK, sound.clone()).unwrap();
    let events = settled_events(&rig.supervisor);
    rig.supervisor.set_state(TRACK, Vec::new()).unwrap();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sound);
    let settled = events.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(settled.bytes, Some(sound));
}

#[test]
fn settled_sounds_follow_the_project_and_the_running_plugin_instance() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let session = rig.handle.view().session.clone();
    let first_epoch = rig.handle.view().epoch();
    let events = settled_events(&rig.supervisor);
    let edit = |gain| {
        let state = sine_state(gain, 0.0);
        rig.supervisor.set_state(TRACK, state.clone()).unwrap();
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.bytes, Some(state));
        assert_eq!(event.slot, slot);
        assert_eq!(event.plugin, SINE);
        event
    };
    let first = edit(0.25);
    assert_eq!(first.epoch, first_epoch);

    let seed = (slot, SINE.to_string(), sine_state(0.6, 1.0));
    let second_epoch = rig.open(session.clone(), vec![seed.clone()]);
    assert_eq!(rig.supervisor.project_states(second_epoch).unwrap(), [seed]);
    let second = edit(0.75);
    assert_eq!(second.epoch, second_epoch);
    assert_ne!(second.epoch, first.epoch);
    assert_eq!(second.slot_instance, first.slot_instance);

    // Reusing the same track id with a seed for a different plugin must
    // start a fresh sine: neither the supplied gain nor the old one survives.
    let wrong = (slot, DELAY.to_string(), sine_state(0.125, 1.0));
    let third_epoch = rig.open(session, vec![wrong]);
    assert_eq!(
        rig.supervisor.project_states(third_epoch).unwrap(),
        [(slot, SINE.to_string(), sine_state(0.5, 0.0))]
    );
    let third = edit(0.875);
    assert_eq!(third.epoch, third_epoch);
    assert_ne!(third.slot_instance, second.slot_instance);
    assert_eq!(third.engine_instance, first.engine_instance);
    assert!(first.sequence < second.sequence && second.sequence < third.sequence);
}

impl Rig {
    pub(super) fn boundary(&self, at: supervisor::CaptureAt) -> supervisor::CapturedStates {
        let view = self.handle.view();
        self.supervisor
            .capture_boundary(view.epoch(), view.session.project.rev, at)
            .expect("submit boundary")
            .recv_timeout(Duration::from_secs(5))
            .expect("supervisor answered the boundary")
            .expect("captured the current project")
    }
}

#[test]
fn a_checkpoint_captures_the_live_knob_without_publishing_a_settled_edit() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let events = settled_events(&rig.supervisor);
    let known = (slot, SINE.to_string(), sine_state(0.25, 0.0));
    rig.supervisor.set_state(TRACK, known.2.clone()).unwrap();
    let event = events.recv_timeout(Duration::from_secs(5)).unwrap();

    // A real, running plugin already sounds different while its opaque
    // state is still the previously observed one.
    rig.handle
        .shared()
        .controls(TRACK, SINE)
        .unwrap()
        .preview(1, 0.75);
    super::p4::wait_gain(&mut rig, 0.75);
    assert_eq!(
        rig.supervisor.last_known_states(rig.rev()).unwrap(),
        [known]
    );
    let checkpoint = rig.boundary(supervisor::CaptureAt::Checkpoint);
    assert_eq!(checkpoint.epoch, event.epoch);
    assert_eq!(checkpoint.revision, event.revision);
    assert_eq!(checkpoint.engine_instance, event.engine_instance);
    assert!(checkpoint.sequence >= event.sequence);
    assert_eq!(
        checkpoint.states,
        [(slot, SINE.to_string(), sine_state(0.75, 0.0))]
    );
    assert!(
        events.try_recv().is_err(),
        "a boundary read emitted an edit"
    );
}

#[test]
fn held_switch_and_close_snapshots_cannot_cross_their_projects() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let seed = |gain| (slot, SINE.to_string(), sine_state(gain, 0.0));
    let before = seed(0.6);
    rig.supervisor.set_state(TRACK, before.2.clone()).unwrap();
    let session = rig.handle.view().session.clone();
    let presets = rig.supervisor.slot_presets(slot).unwrap();
    let quiet = presets.iter().find(|p| p.name == "Quiet").unwrap();
    let source = rig.boundary(supervisor::CaptureAt::Switch);
    assert_eq!(source.states.as_slice(), std::slice::from_ref(&before));
    assert!(
        rig.supervisor
            .set_state(TRACK, sine_state(0.4, 0.0))
            .is_err()
    );
    assert!(rig.supervisor.slot_load_preset(slot, &quiet.id).is_err());
    assert!(rig.supervisor.slot_editor(slot, true).is_err());
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), before.2);

    let opened = seed(0.7);
    let revision = rig.open(session, vec![opened.clone()]);
    assert_eq!(rig.supervisor.project_states(revision).unwrap(), [opened]);
    let stale = rig
        .supervisor
        .capture_boundary(source.epoch, revision, supervisor::CaptureAt::Checkpoint)
        .and_then(|rx| {
            rx.recv_timeout(Duration::from_secs(5))
                .expect("stale capture answered")
        });
    assert!(
        stale.is_err(),
        "old epoch cannot capture the new project's bytes"
    );
    let next = seed(0.8);
    rig.supervisor.set_state(TRACK, next.2.clone()).unwrap();
    let destination = rig.boundary(supervisor::CaptureAt::Close);
    assert_ne!(destination.epoch, source.epoch);
    assert_eq!(destination.states, [next]);
    assert_eq!(
        source.states,
        [before],
        "source retained its own captured bytes"
    );
    drop(source);
    assert!(
        rig.supervisor
            .set_state(TRACK, sine_state(0.45, 0.0))
            .is_err(),
        "dropping an older project's guard must not unseal the current project"
    );
    drop(destination);
    rig.supervisor
        .set_state(TRACK, sine_state(0.9, 0.0))
        .unwrap();

    // The disk operation can refuse the switch before the conductor opens
    // anything. Releasing that snapshot makes the source editable again.
    let abandoned = rig.boundary(supervisor::CaptureAt::Switch);
    assert!(
        rig.supervisor
            .set_state(TRACK, sine_state(0.4, 0.0))
            .is_err()
    );
    drop(abandoned);
    rig.supervisor
        .set_state(TRACK, sine_state(0.4, 0.0))
        .unwrap();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sine_state(0.4, 0.0));
}

#[test]
fn cursor_boundaries_keep_seeded_states_including_ones_above_one_mib() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    const MISSING: &str = "clap:missing.synth";
    let slot = SlotKey::Instrument { track: TRACK };
    let mut session = rig.handle.view().session.clone();
    Arc::make_mut(&mut session.project.tracks[0])
        .instrument
        .as_mut()
        .unwrap()
        .plugin = MISSING.into();
    // A project made on another machine brings a seed even when its plugin
    // cannot run here. A full boundary must preserve the entire state.
    for len in [1024 * 1024, 1024 * 1024 + 1] {
        let seed = (slot, MISSING.to_string(), vec![0xA5; len]);
        let rev = rig.open(session.clone(), vec![seed.clone()]);
        let snapshot = rig.boundary(supervisor::CaptureAt::CursorMove);
        assert_eq!(snapshot.revision, rev);
        assert_eq!(snapshot.states.len(), 1);
        assert!(
            snapshot.states[0] == seed,
            "cursor boundary lost a {len}-byte seed"
        );
    }
}

pub(crate) fn sine_editor_id(title: &str) -> u32 {
    let info = std::process::Command::new("xwininfo")
        .args(["-name", title])
        .output()
        .unwrap();
    assert!(info.status.success(), "native editor {title} must exist");
    let info = String::from_utf8(info.stdout).unwrap();
    let id = info
        .split("Window id: 0x")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    u32::from_str_radix(id, 16).unwrap()
}

/// Send a press or release directly to the test plugin's embedded gain control.
pub(crate) fn sine_editor_button(title: &str, x: i16, pressed: bool) {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{self, ConnectionExt as _, EventMask};

    let host = sine_editor_id(title);
    let (conn, screen) = x11rb::connect(None).unwrap();
    let children = conn.query_tree(host).unwrap().reply().unwrap().children;
    let [editor] = children[..] else {
        panic!("expected embedded gain control in {children:?}")
    };
    let event = xproto::ButtonPressEvent {
        response_type: if pressed {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        },
        detail: 1,
        root: conn.setup().roots[screen].root,
        event: editor,
        event_x: x,
        event_y: 10,
        same_screen: true,
        ..Default::default()
    };
    let mask = if pressed {
        EventMask::BUTTON_PRESS
    } else {
        EventMask::BUTTON_RELEASE
    };
    conn.send_event(false, editor, mask, event)
        .unwrap()
        .check()
        .unwrap();
}

fn observe_without_dsp(rig: &Rig, gain: f64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rig
        .supervisor
        .params(TRACK)
        .unwrap()
        .iter()
        .any(|p| p.id == 1 && p.value == gain)
    {
        assert!(Instant::now() < deadline, "editor did not change its gain");
    }
}

/// The project and the live helper must both have reached the displayed gain before
/// another physical gesture. Drive the actual callback while its receipt is pending.
fn expect_committed_gain(rig: &mut Rig, gain: f64) {
    let view = rig.handle.view();
    let capture = rig
        .supervisor
        .capture_boundary(
            view.epoch(),
            view.session.project.rev,
            supervisor::CaptureAt::Checkpoint,
        )
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match capture.try_recv() {
            Ok(result) => {
                assert_eq!(result.unwrap().states[0].2, sine_state(gain, 0.0));
                return;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => panic!("capture worker stopped"),
            Err(crossbeam_channel::TryRecvError::Empty) => rig.run(1),
        };
        assert!(
            Instant::now() < until,
            "project gain did not reach the helper"
        );
    }
}

#[test]
fn a_native_drag_ending_at_cursor_capture_belongs_to_the_source_history() {
    if std::env::var("KM_XVFB").as_deref() != Ok("1") {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let pid = rig.strip().pid.unwrap();
    let name = format!("Cursor {pid}");
    let title = format!("{name}: KM Test Sine");
    rig.submit(vec![Command::RenameTrack { track: TRACK, name }]);
    rig.submit(vec![Command::SetParam {
        track: TRACK,
        plugin: SINE.into(),
        id: 1,
        value: 0.625,
    }]);
    rig.submit(vec![Command::SetTempo { bpm: 149.0 }]);
    rig.supervisor.editor(TRACK, true).unwrap();
    expect_committed_gain(&mut rig, 0.625);
    sine_editor_button(&title, 64, true);
    super::p4::wait_gain(&mut rig, 0.25);
    // An active CLAP plugin emits its gesture on the audio thread. Run
    // the source block and finish the helper's turn before capturing.
    rig.run(4);
    rig.supervisor.params(TRACK).unwrap();
    let source = rig.boundary(supervisor::CaptureAt::CursorMove);
    assert_eq!(source.states[0].2, sine_state(0.25, 0.0));
    // Also let the device keep processing between capture and the cursor move.
    rig.run(4);
    rig.supervisor.params(TRACK).unwrap();
    let wait = Duration::from_secs(5);
    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    drop(source);
    // Two replies let the supervisor consume notices following the cursor move,
    // before Redo checks the conductor's actual history.
    for _ in 0..2 {
        rig.supervisor.state(TRACK).unwrap();
    }
    assert!(
        rig.handle.redo().recv_timeout(wait).unwrap().is_some(),
        "a source drag erased Redo"
    );

    // Release the original button on the restored cursor before starting a new drag.
    expect_committed_gain(&mut rig, 0.625);
    sine_editor_button(&title, 64, false);
    observe_without_dsp(&rig, 0.25);
    super::p4::wait_gain(&mut rig, 0.625);

    // A canceled write leaves its drag valid; releasing it in the same editor
    // must reach the project normally.
    sine_editor_button(&title, 96, true);
    super::p4::wait_gain(&mut rig, 0.375);
    drop(rig.boundary(supervisor::CaptureAt::CursorMove));
    sine_editor_button(&title, 96, false);
    let handle = rig.handle.clone();
    let wait_for_gain_edit = |rig: &mut Rig, gain| {
        rig.wait_for(
            &format!("the native gain to reach {gain} in the project"),
            |_| {
                let view = handle.view();
                let track = view.session.project.track(TRACK).unwrap();
                track.instrument.as_ref().unwrap().params.get(&1) == Some(&gain)
            },
        );
    };
    wait_for_gain_edit(&mut rig, 0.375);
    expect_committed_gain(&mut rig, 0.375);
    sine_editor_button(&title, 128, true);
    sine_editor_button(&title, 128, false);
    wait_for_gain_edit(&mut rig, 0.5);
}

#[test]
fn a_native_drag_withheld_by_dsp_cannot_land_after_a_cursor_move() {
    if std::env::var("KM_XVFB").as_deref() != Ok("1") {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let pid = rig.strip().pid.unwrap();
    let name = format!("Stalled cursor {pid}");
    let title = format!("{name}: KM Test Sine");
    rig.submit(vec![Command::RenameTrack { track: TRACK, name }]);
    rig.submit(vec![Command::SetTempo { bpm: 149.0 }]);
    rig.supervisor.editor(TRACK, true).unwrap();
    let editor = sine_editor_id(&title);

    // While no audio blocks run, the plugin's main thread still changes its
    // gain. The complete Begin/Value/End triplet waits for a CLAP flush.
    sine_editor_button(&title, 64, true);
    sine_editor_button(&title, 64, false);
    observe_without_dsp(&rig, 0.25);

    let source = rig.handle.view();
    let wait = Duration::from_secs(5);
    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    let late = rig
        .supervisor
        .capture_boundary(
            source.epoch(),
            source.session.project.rev,
            supervisor::CaptureAt::CursorMove,
        )
        .unwrap()
        .recv_timeout(wait)
        .unwrap();
    assert!(late.is_err(), "late source capture must be refused");
    // Let the supervisor adopt the cursor before the first destination block.
    rig.supervisor.params(TRACK).unwrap();
    assert_eq!(sine_editor_id(&title), editor, "Undo replaced the window");
    assert!(rig.handle.view().redo.is_some());
    super::p4::wait_gain(&mut rig, 0.5);
    // Synchronize the helper's main loop and the supervisor's notice reader.
    for _ in 0..3 {
        rig.supervisor.params(TRACK).unwrap();
    }
    assert!(
        rig.handle.redo().recv_timeout(wait).unwrap().is_some(),
        "a gesture withheld by DSP erased Redo when audio resumed"
    );

    rig.supervisor.params(TRACK).unwrap();
    assert_eq!(sine_editor_id(&title), editor, "Redo replaced the window");

    // A refused cursor move keeps the very same kind of flushed gesture on
    // the source, without needing a destination block to deliver it.
    sine_editor_button(&title, 96, true);
    sine_editor_button(&title, 96, false);
    observe_without_dsp(&rig, 0.375);
    drop(rig.boundary(supervisor::CaptureAt::CursorMove));
    let deadline = Instant::now() + wait;
    loop {
        let view = rig.handle.view();
        let track = view.session.project.track(TRACK).unwrap();
        if track.instrument.as_ref().unwrap().params.get(&1) == Some(&0.375) {
            break;
        }
        rig.supervisor.params(TRACK).unwrap();
        assert!(
            Instant::now() < deadline,
            "canceled move lost the withheld gesture"
        );
    }
}

#[test]
fn a_native_click_immediately_after_redo_reaches_the_restored_cursor() {
    if std::env::var("KM_XVFB").as_deref() != Ok("1") {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let pid = rig.strip().pid.unwrap();
    let name = format!("Redo click {pid}");
    let title = format!("{name}: KM Test Sine");
    rig.submit(vec![
        Command::RenameTrack { track: TRACK, name },
        Command::SetParam {
            track: TRACK,
            plugin: SINE.into(),
            id: 1,
            value: 0.5,
        },
    ]);
    rig.submit(vec![Command::SetTempo { bpm: 149.0 }]);
    let wait = Duration::from_secs(5);
    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    rig.supervisor.editor(TRACK, true).unwrap();
    expect_committed_gain(&mut rig, 0.5);
    let editor = sine_editor_id(&title);

    // Keep the supervisor on the source until the conductor has restored the
    // destination. The test drives its own device, so no blocks run meanwhile.
    let source = rig.handle.view();
    let (parked, entered) = crossbeam_channel::bounded(1);
    let (resume, release) = crossbeam_channel::bounded(1);
    rig.supervisor
        .after_cursor(source.epoch(), source.cursor_revision, move |ready| {
            parked.send(ready).unwrap();
            release.recv_timeout(wait).expect("release source");
        });
    entered.recv_timeout(wait).unwrap().unwrap();
    let redo = rig.handle.redo();
    // Drain the conductor's queue without waiting for the editor's move receipt.
    rig.handle.set_closing(false).recv_timeout(wait).unwrap();
    let destination = rig.handle.view();
    assert_eq!(destination.session.project.tempo.bpm, 149.0);
    let (done, ready) = crossbeam_channel::bounded(1);
    rig.supervisor.after_cursor(
        destination.epoch(),
        destination.cursor_revision,
        move |result| done.send(result).unwrap(),
    );
    assert!(matches!(
        ready.try_recv(),
        Err(crossbeam_channel::TryRecvError::Empty)
    ));
    resume.send(()).unwrap();
    let deadline = Instant::now() + wait;
    loop {
        match ready.try_recv() {
            Ok(result) => break result.expect("the editor reached the destination"),
            Err(crossbeam_channel::TryRecvError::Empty) => drop(rig.run(1)),
            Err(crossbeam_channel::TryRecvError::Disconnected) => panic!("supervisor stopped"),
        }
        assert!(Instant::now() < deadline, "editor never reached Redo");
    }
    assert!(redo.recv_timeout(wait).unwrap().is_some());

    // Send the click before any parameter query or additional device block.
    sine_editor_button(&title, 192, true);
    sine_editor_button(&title, 192, false);
    let handle = rig.handle.clone();
    rig.wait_for("the post-Redo native click to reach the project", |_| {
        let view = handle.view();
        let track = view.session.project.track(TRACK).unwrap();
        track.instrument.as_ref().unwrap().params.get(&1) == Some(&0.75)
    });
    expect_committed_gain(&mut rig, 0.75);
    assert_eq!(rig.strip().pid, Some(pid));
    assert_eq!(sine_editor_id(&title), editor);
}

#[test]
fn a_cursor_that_leaves_an_insert_dormant_keeps_its_open_editor() {
    if std::env::var("KM_XVFB").as_deref() != Ok("1") {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let name = format!("Dormant editor {}", rig.strip().pid.unwrap());
    let title = format!("{name}: KM Test Sine");
    rig.submit(vec![Command::RenameTrack { track: TRACK, name }]);
    let insert = rig.insert_running(StripRef::Track { track: TRACK }, SINE);
    let slot = SlotKey::Insert { insert };
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    rig.wait_for("the insert without an input to go dormant", |s| {
        s.iter().all(|i| i.slot != slot)
    });
    let wait = Duration::from_secs(5);
    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    rig.wait_for("Undo restored the insert's source", |s| {
        s.iter()
            .any(|i| i.slot == slot && i.state == SlotState::Running)
    });
    rig.supervisor.slot_editor(slot, true).unwrap();
    let window = sine_editor_id(&title);
    assert!(rig.handle.redo().recv_timeout(wait).unwrap().is_some());
    rig.supervisor.slot_params(slot).unwrap();
    assert_eq!(sine_editor_id(&title), window);
    rig.supervisor.slot_editor(slot, false).unwrap();
    rig.wait_for("the closed, dormant insert to leave", |s| {
        s.iter().all(|i| i.slot != slot)
    });
}

#[test]
fn abandoning_a_switch_reopens_the_native_editor_on_its_original_helper() {
    if std::env::var("KM_XVFB").as_deref() != Ok("1") {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let pid = rig.strip().pid.expect("running sine helper");
    let track_name = format!("Source {pid}");
    let title = format!("{track_name}: KM Test Sine");
    rig.submit(vec![Command::RenameTrack {
        track: TRACK,
        name: track_name,
    }]);

    // Query the actual X11 client as well as the supervisor's editor flag.
    // The test-specific title isolates this helper from other test windows.
    let window_exists = || {
        std::process::Command::new("xprop")
            .args(["-name", &title, "WM_NAME"])
            .output()
            .expect("xprop from scripts/with-xvfb.sh")
            .status
            .success()
    };
    let editor_is = |status: &[StripInfo], open| {
        status.iter().any(|slot| {
            slot.pid == Some(pid) && slot.state == SlotState::Running && slot.editor == open
        }) && window_exists() == open
    };
    rig.supervisor.editor(TRACK, true).unwrap();
    rig.wait_for("the sine helper's native window", |s| editor_is(s, true));
    let source = rig.boundary(supervisor::CaptureAt::Switch);
    rig.wait_for("the sealed source window to close", |s| editor_is(s, false));
    drop(source);
    rig.wait_for("the same helper's native window to reopen", |s| {
        editor_is(s, true)
    });
}

#[test]
fn concurrent_reads_of_a_sealed_source_leave_the_last_known_bytes_untouched() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let known = (slot, SINE.to_string(), sine_state(0.25, 0.0));
    rig.supervisor.set_state(TRACK, known.2.clone()).unwrap();
    let rev = rig.rev();
    rig.handle
        .shared()
        .controls(TRACK, SINE)
        .unwrap()
        .preview(1, 0.75);
    super::p4::wait_gain(&mut rig, 0.75);

    let source = rig.boundary(supervisor::CaptureAt::Switch);
    let supervisor = &rig.supervisor;
    let live = (slot, SINE.to_string(), sine_state(0.75, 0.0));
    std::thread::scope(|scope| {
        let single = scope.spawn(|| supervisor.state(TRACK).unwrap());
        let project = supervisor.project_states(rev).unwrap();
        assert_eq!(single.join().unwrap(), live.2);
        assert_eq!(project.as_slice(), std::slice::from_ref(&live));
    });
    assert_eq!(
        supervisor.last_known_states(rev).unwrap().as_slice(),
        std::slice::from_ref(&known)
    );
    assert_eq!(source.states, [live]);
}

#[test]
fn a_project_switch_keeps_the_last_sound_from_the_running_helper() {
    use crate::projects::{
        Handle as Projects,
        file::{Content, encode},
    };
    use crate::tests::journal_tests::test_dir;

    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let home = test_dir("folder-live-helper");
    let original = rig.handle.view().session.clone();
    let seed = |gain| {
        (
            SlotKey::Instrument { track: TRACK },
            SINE.to_owned(),
            sine_state(gain, 0.0),
        )
    };
    let content = Content::of(&original.project, &original.perf, vec![seed(0.25)]);
    let file = home.join("Keys.kmproj");
    std::fs::write(&file, encode(&content, None, false).unwrap()).unwrap();
    let projects = Projects::start(rig.handle.clone(), home.clone()).unwrap();
    projects.attach_engine(&rig.supervisor);
    projects.import(&file).unwrap();
    projects.duplicate("Second", Author::User).unwrap();
    let second = seed(0.75);
    rig.supervisor.set_state(TRACK, second.2.clone()).unwrap();
    projects.open("Keys", Author::User).unwrap();
    assert_eq!(
        std::fs::read(home.join("projects/Second/states/instrument-0.state")).unwrap(),
        second.2
    );
    assert_eq!(
        rig.supervisor.project_states(rig.rev()).unwrap(),
        [seed(0.25)]
    );
    projects.open("Second", Author::User).unwrap();
    assert_eq!(rig.supervisor.project_states(rig.rev()).unwrap(), [second]);
    projects.close(Duration::from_secs(5)).unwrap();
}

fn cursor_insert() -> Option<(Rig, InsertId, String)> {
    if std::env::var("KM_XVFB").as_deref() != Ok("1") {
        return None;
    }
    let mut rig = Rig::start(128, 50.0, a4_all_bar())?;
    let name = format!("Insert cursor {}", rig.strip().pid.unwrap());
    let title = format!("{name}: KM Test Sine");
    rig.submit(vec![Command::RenameTrack { track: TRACK, name }]);
    let insert = rig.insert_running(StripRef::Track { track: TRACK }, SINE);
    Some((rig, insert, title))
}

fn helper_gain(supervisor: &Supervisor, slot: SlotKey) -> f64 {
    supervisor
        .slot_params(slot)
        .unwrap()
        .into_iter()
        .find(|p| p.id == 1)
        .expect("sine gain")
        .value
}

fn move_with_open_insert(rig: &mut Rig, slot: SlotKey, action: conductor::CursorAction) {
    // Forward the conductor's actual completion to the supervisor. Wait until it
    // publishes the destination mix plan before driving the first device block.
    let (notify, published) = crossbeam_channel::bounded(1);
    rig.handle
        .after_cursor(Box::new(move |epoch, cursor, done| {
            notify.send((epoch, cursor, done)).unwrap();
        }));
    let receipt = rig.handle.move_history(action);
    let (epoch, cursor, done) = published.recv_timeout(Duration::from_secs(5)).unwrap();
    rig.supervisor.after_cursor(epoch, cursor, done);
    rig.supervisor.slot_params(slot).unwrap();
    rig.wait_for("the open insert's history receipt", |_| !receipt.is_empty());
    assert!(
        receipt
            .try_recv()
            .unwrap()
            .expect("the editor reached the selected step")
            .is_some()
    );
}

#[test]
fn a_cursor_receipt_restores_the_bypassed_insert_before_its_next_native_click() {
    let Some((mut rig, insert, title)) = cursor_insert() else {
        return;
    };
    let slot = SlotKey::Insert { insert };
    let bypass = |bypass| Command::BypassInsert { insert, bypass };
    let gain = |value| Command::SetInsertParam {
        insert,
        id: 1,
        value,
    };
    // This step's saved override differs from both its opaque patch and the
    // running source. The selected insert receives no audio while bypassed.
    rig.submit(vec![bypass(true), gain(0.25)]);
    let destination = rig.handle.view().current_step;
    rig.sync();
    rig.submit(vec![bypass(false), gain(0.5)]);
    rig.sync();
    rig.supervisor.slot_editor(slot, true).unwrap();
    let window = sine_editor_id(&title);
    assert_eq!(helper_gain(&rig.supervisor, slot), 0.5);

    move_with_open_insert(&mut rig, slot, conductor::CursorAction::Undo);
    let landed = rig.handle.view();
    let restored = helper_gain(&rig.supervisor, slot);
    // Click the old physical value. The sine only sends a Value when its
    // knob moves, so an editor left at 0.5 would silently lose this edit.
    sine_editor_button(&title, 128, true);
    sine_editor_button(&title, 128, false);
    assert_eq!(restored, 0.25, "helper gain when Undo reported success");
    assert_eq!(landed.current_step, destination);
    let effect = landed.session.project.insert(insert).unwrap().2;
    assert!(effect.bypass);
    assert_eq!(effect.params[&1], 0.25);
    assert_eq!(sine_editor_id(&title), window);

    let handle = rig.handle.clone();
    rig.wait_for(
        "the bypassed insert's native click to reach the project",
        |_| {
            handle
                .view()
                .session
                .project
                .insert(insert)
                .unwrap()
                .2
                .params
                .get(&1)
                == Some(&0.5)
        },
    );
    rig.submit(vec![bypass(false)]);
    rig.sync();
    assert_eq!(
        rig.handle
            .view()
            .session
            .project
            .insert(insert)
            .unwrap()
            .2
            .params[&1],
        0.5
    );
    assert_eq!(helper_gain(&rig.supervisor, slot), 0.5);
}

#[test]
fn a_cursor_receipt_restores_the_open_dormant_inserts_gain_on_redo() {
    let Some((mut rig, insert, title)) = cursor_insert() else {
        return;
    };
    let slot = SlotKey::Insert { insert };
    // Undo will restore a running 0.5 helper. Redo must deliver 0.25 to
    // that same editor after removing its only source of audio.
    rig.submit(vec![
        Command::SetInsertParam {
            insert,
            id: 1,
            value: 0.25,
        },
        Command::SetInstrument {
            track: TRACK,
            plugin: None,
        },
    ]);
    let destination = rig.handle.view().current_step;
    rig.wait_for("the closed dormant insert to leave", |s| {
        s.iter().all(|i| i.slot != slot)
    });
    assert!(
        rig.handle
            .undo()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_some()
    );
    rig.wait_for("Undo to restore the running insert", |s| {
        s.iter()
            .any(|i| i.slot == slot && i.state == SlotState::Running)
    });
    rig.supervisor.slot_editor(slot, true).unwrap();
    let window = sine_editor_id(&title);
    assert_eq!(helper_gain(&rig.supervisor, slot), 0.5);

    move_with_open_insert(&mut rig, slot, conductor::CursorAction::Redo);
    assert_eq!(
        helper_gain(&rig.supervisor, slot),
        0.25,
        "helper gain when Redo reported success"
    );
    let landed = rig.handle.view();
    assert_eq!(landed.current_step, destination);
    assert!(
        landed
            .session
            .project
            .track(TRACK)
            .unwrap()
            .instrument
            .is_none()
    );
    assert_eq!(
        landed.session.project.insert(insert).unwrap().2.params[&1],
        0.25
    );
    assert_eq!(sine_editor_id(&title), window);
}
