use super::*;
use crate::{
    command::Created,
    engine::supervisor::SlotKey,
    projects::{
        Handle as Projects,
        file::{Content, encode},
    },
    tests::journal_tests::{have_git, test_dir},
};

fn new_sine_track(name: &str) -> Vec<Command> {
    vec![
        Command::AddTrack {
            name: name.into(),
            role: None,
        },
        Command::SetInstrument {
            track: TRACK,
            plugin: Some(SINE.into()),
        },
    ]
}

#[test]
fn redo_restores_an_instrument_but_a_reused_track_starts_and_reopens_with_its_own_sound() {
    if !have_git() {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let wait = Duration::from_secs(8);
    let home = test_dir("replacement-track-state");
    let projects = Projects::start(rig.handle.clone(), home.clone()).unwrap();
    projects.attach_engine(&rig.supervisor);
    let folder = projects.status().name;
    let file = home
        .join("projects")
        .join(&folder)
        .join("states/instrument-0.state");
    let slot = SlotKey::Instrument { track: TRACK };
    let absent = |rig: &mut Rig| {
        rig.wait_for("the track's instrument to unload", |slots| {
            slots.iter().all(|s| s.slot != slot)
        });
        assert!(rig.handle.view().session.project.track(TRACK).is_none());
    };
    let ready = |rig: &mut Rig| {
        rig.wait_for("the track's instrument to run", |slots| {
            slots
                .iter()
                .any(|s| s.slot == slot && s.state == SlotState::Running)
        });
    };

    absent(&mut rig);
    assert_eq!(
        rig.submit(new_sine_track("Lead")).created,
        [Created::Track(TRACK)]
    );
    ready(&mut rig);
    let epoch = rig.handle.view().epoch();
    let initial = rig.supervisor.state(TRACK).unwrap();
    let helper_pid = rig.strip().pid.unwrap();
    let old = sine_state(0.25, 1.0);
    rig.supervisor.set_state(TRACK, old.clone()).unwrap();
    projects.checkpoint("Lead patch", Author::User).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), old);

    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), initial);
    assert_eq!(
        rig.strip().pid,
        Some(helper_pid),
        "moving between sounds keeps the running instrument"
    );
    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    absent(&mut rig);
    assert!(rig.handle.redo().recv_timeout(wait).unwrap().is_some());
    assert!(rig.handle.redo().recv_timeout(wait).unwrap().is_some());
    ready(&mut rig);
    assert_eq!(
        rig.supervisor.state(TRACK).unwrap(),
        old,
        "Redo lost Lead's sound"
    );

    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    absent(&mut rig);
    assert_eq!(
        rig.submit(new_sine_track("Replacement")).created,
        [Created::Track(TRACK)]
    );
    ready(&mut rig);
    let view = rig.handle.view();
    assert_eq!(view.epoch(), epoch);
    let live = rig.supervisor.state(TRACK).unwrap();
    let captured = {
        let captured = rig.boundary(supervisor::CaptureAt::Checkpoint);
        assert_eq!(
            (captured.epoch, captured.revision),
            (epoch, view.session.project.rev)
        );
        assert!(captured.unavailable.is_empty());
        captured.states.clone()
    };
    projects
        .checkpoint("Replacement patch", Author::User)
        .unwrap();
    let saved = std::fs::read(&file).unwrap();

    projects.new_project(Author::User).unwrap();
    absent(&mut rig);
    projects.open(&folder, Author::User).unwrap();
    ready(&mut rig);
    assert_eq!(
        rig.handle.view().session.project.track(TRACK).unwrap().name,
        "Replacement"
    );
    let reopened = rig.supervisor.state(TRACK).unwrap();
    projects.close(wait).unwrap();
    std::fs::remove_dir_all(home).unwrap();

    let default = sine_state(0.5, 0.0);
    assert_eq!(live, default, "the replacement inherited Lead's live sound");
    assert_eq!(captured, [(slot, SINE.to_owned(), default.clone())]);
    assert_eq!(
        saved, default,
        "the replacement checkpoint saved Lead's sound"
    );
    assert_eq!(
        reopened, default,
        "the replacement reopened with Lead's sound"
    );
}

#[test]
fn a_reused_track_gets_its_own_sound_when_the_supervisor_never_sees_it_absent() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let old = sine_state(0.25, 1.0);
    rig.supervisor.set_state(TRACK, old.clone()).unwrap();
    let original = rig.handle.view();
    let next_rev = original.session.project.rev + 1;
    let (entered, waiting) = crossbeam_channel::bounded(1);
    let (resume, paused) = crossbeam_channel::bounded(1);
    let wait = Duration::from_secs(8);
    rig.supervisor
        .before_load(std::sync::Arc::new(move |session, _| {
            if session.project.rev == next_rev {
                entered.send(()).unwrap();
                paused.recv_timeout(wait).expect("replacement completed");
            }
        }));

    // Hold the supervisor on the old track while the conductor replaces it.
    rig.submit(vec![Command::AddInsert {
        strip: StripRef::Master,
        plugin: DELAY.into(),
        at: None,
    }]);
    waiting
        .recv_timeout(wait)
        .expect("supervisor entered before-load");
    for _ in 0..2 {
        assert!(rig.handle.undo().recv_timeout(wait).unwrap().is_some());
    }
    assert!(rig.handle.view().session.project.track(TRACK).is_none());
    assert_eq!(
        rig.submit(new_sine_track("Replacement")).created,
        [Created::Track(TRACK)]
    );
    resume.send(()).unwrap();

    let slot = SlotKey::Instrument { track: TRACK };
    let captured = rig.boundary(supervisor::CaptureAt::Checkpoint);
    assert!(captured.unavailable.is_empty());
    let default = sine_state(0.5, 0.0);
    assert_eq!(captured.states, [(slot, SINE.to_owned(), default.clone())]);
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), default);
    assert_eq!(
        rig.supervisor
            .states_for(&original.session.project)
            .unwrap(),
        [(slot, SINE.to_owned(), old)],
        "a render of the original project still owns its sound"
    );
}

#[test]
fn closing_after_a_helper_dies_keeps_its_checkpointed_sound() {
    if !have_git() {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let home = test_dir("checkpoint-then-crash");
    let session = rig.handle.view().session.clone();
    let slot = SlotKey::Instrument { track: TRACK };
    let old = (slot, SINE.to_owned(), sine_state(0.25, 0.0));
    let live = sine_state(0.75, 0.0);
    let file = home.join("Keys.kmproj");
    let content = Content::of(&session.project, &session.perf, vec![old.clone()]);
    std::fs::write(&file, encode(&content, None, false).unwrap()).unwrap();
    let projects = Projects::start(rig.handle.clone(), home.clone()).unwrap();
    projects.attach_engine(&rig.supervisor);
    projects.import(&file).unwrap();
    rig.wait_for("the imported sine is running", |s| {
        s.iter()
            .any(|slot| slot.plugin == SINE && slot.state == SlotState::Running)
    });
    let helper = rig.strip().pid.unwrap();
    let rev = rig.handle.view().session.project.rev;
    rig.handle
        .shared()
        .controls(TRACK, SINE)
        .unwrap()
        .preview(1, 0.75);
    super::p4::wait_gain(&mut rig, 0.75);
    assert_eq!(
        rig.supervisor.last_known_states(rev).unwrap().as_slice(),
        std::slice::from_ref(&old)
    );
    let running = rig.boundary(supervisor::CaptureAt::Checkpoint);
    assert!(running.unavailable.is_empty());
    assert_eq!(running.states, [(slot, SINE.to_owned(), live.clone())]);
    projects.checkpoint("Live sound", Author::User).unwrap();
    let state = home.join("projects/Keys/states/instrument-0.state");
    assert_eq!(std::fs::read(&state).unwrap(), live);

    signal(helper, rustix::process::Signal::KILL);
    rig.wait_for("the checkpointed helper is gone", |s| {
        s.iter()
            .any(|slot| slot.plugin == SINE && slot.state == SlotState::Crashed)
    });
    let crashed = rig.boundary(supervisor::CaptureAt::Checkpoint);
    assert_eq!(crashed.unavailable, [(slot, SINE.to_owned())]);
    assert_eq!(crashed.states, [old]);
    projects.close(Duration::from_secs(5)).unwrap();
    assert_eq!(
        std::fs::read(state).unwrap(),
        live,
        "Close replaced the acknowledged checkpoint with an older helper state"
    );
    drop(projects);
    drop(rig);

    let mut restarted = Rig::start(128, 50.0, a4_all_bar()).unwrap();
    let reopened = Projects::start(restarted.handle.clone(), home.clone()).unwrap();
    reopened.attach_engine(&restarted.supervisor);
    restarted.sync();
    assert_eq!(reopened.status().name, "Keys");
    assert_eq!(restarted.supervisor.slot_state(slot).unwrap(), live);
    reopened.close(Duration::from_secs(5)).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_native_edit_overflow_keeps_the_last_sound_at_every_project_boundary() {
    if !have_git() {
        return;
    }
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let home = test_dir("checkpoint-then-overflow");
    let session = rig.handle.view().session.clone();
    let slot = SlotKey::Instrument { track: TRACK };
    let known = (slot, SINE.to_owned(), sine_state(0.25, 0.0));
    let file = home.join("Keys.kmproj");
    let content = Content::of(&session.project, &session.perf, vec![known.clone()]);
    std::fs::write(&file, encode(&content, None, false).unwrap()).unwrap();
    let projects = Projects::start(rig.handle.clone(), home.clone()).unwrap();
    projects.attach_engine(&rig.supervisor);
    projects.import(&file).unwrap();
    rig.wait_for("the imported sine is running", |s| {
        s.iter()
            .any(|slot| slot.plugin == SINE && slot.state == SlotState::Running)
    });
    let gain = rig.supervisor.slot_state(slot).unwrap();
    assert_eq!(gain, known.2);
    projects
        .checkpoint("Before the gesture", Author::User)
        .unwrap();
    rig.supervisor
        .slot_set_state(
            slot,
            b"km-test: flood native gain edits on the next block".to_vec(),
        )
        .unwrap();
    rig.run(1);
    let loss = rig.supervisor.slot_state(slot).unwrap_err();
    assert!(loss.contains("overflow"), "{loss}");
    for at in [
        supervisor::CaptureAt::CursorMove,
        supervisor::CaptureAt::Switch,
        supervisor::CaptureAt::Close,
        supervisor::CaptureAt::Checkpoint,
    ] {
        let captured = rig.boundary(at);
        assert_eq!(captured.unavailable, [(slot, SINE.to_owned())], "{at:?}");
        assert_eq!(
            captured.states.as_slice(),
            std::slice::from_ref(&known),
            "{at:?}"
        );
    }
    projects
        .checkpoint("After the gesture", Author::User)
        .unwrap();
    assert!(projects.status().warning.unwrap().contains(SINE));
    projects.close(Duration::from_secs(5)).unwrap();
    assert_eq!(
        std::fs::read(home.join("projects/Keys/states/instrument-0.state")).unwrap(),
        known.2
    );
    std::fs::remove_dir_all(home).unwrap();
}
