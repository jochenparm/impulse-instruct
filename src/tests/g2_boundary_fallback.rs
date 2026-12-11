use super::*;
use crate::{
    engine::supervisor::SlotKey,
    projects::{
        Handle as Projects,
        file::{Content, encode},
    },
    tests::journal_tests::{have_git, test_dir},
};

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
    std::fs::remove_dir_all(home).unwrap();
}
