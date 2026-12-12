use std::sync::OnceLock;

use super::*;

fn until(what: &str, ready: impl Fn() -> bool) {
    let end = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < end, "waited for {what}");
        std::thread::yield_now();
    }
}

fn queue_scene(leader: &mut Leader) -> Arc<OnceLock<Option<u64>>> {
    leader.jam.as_mut().unwrap().next_scene = Some(SceneId(4));
    let view = leader.conductor.view();
    let tempo = view.session.project.tempo;
    let clock = JamClock {
        bar: 0,
        bpm: tempo.bpm,
        beats_per_bar: tempo.num,
    };
    leader.carry_out(Directive::Launch { at_bar: 1 }, &clock, &view);
    let jam = leader.jam.as_ref().unwrap();
    jam.launching.as_ref().unwrap().landing.clone()
}

#[test]
fn a_stopped_jams_queued_launch_is_refused_at_the_bar() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    conductor
        .submit(band())
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let before = conductor.view().session.project.rev;
    conductor.shared().clock.set(true, 1000.0);
    let mut leader = leader(&conductor);
    leader.models = scripted_models(Vec::new(), Vec::new());
    leader.set_jam(true, None);
    let old = queue_scene(&mut leader);
    until("queued scene", || conductor.view().upcoming.is_some());
    assert!(old.get().is_none());

    leader.set_jam(false, None);
    leader.set_jam(true, None);
    let fresh = queue_scene(&mut leader);
    conductor.shared().clock.set(true, BAR - 192.0);
    until("both launch receipts", || {
        old.get().is_some() && fresh.get().is_some()
    });
    assert_eq!(old.get(), Some(&None));
    assert_eq!(fresh.get(), Some(&Some(BAR as u64)));
    let view = conductor.view();
    assert_eq!(view.session.project.rev, before + 1);
    assert_eq!(view.session.project.tracks[0].timeline.len(), 1);
}

#[test]
fn delayed_controls_cannot_act_on_a_restarted_jam_in_the_same_bar() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let epoch = conductor.view().epoch();
    let agent = spawn_with(
        conductor,
        Registry::default(),
        scripted_models(Vec::new(), Vec::new()),
        Outside::new(None, "/nonexistent".into()).without_provider(),
    );
    let initial = agent.status(|s| s.jam_generation);
    agent.jam_when(epoch, initial, true);
    until("jam A", || agent.status(|s| s.jam));
    let a = agent.status(|s| s.jam_generation);
    agent.jam(false);
    agent.jam(true);
    until("jam B in the same project", || {
        agent.status(|s| s.jam && s.jam_generation != a)
    });
    let (b, section) = agent.status(|s| (s.jam_generation, s.sections.clone().unwrap()));

    agent.adjust_section_when(epoch, a, section.start_bar, jam::Adjustment::Extend);
    agent.jam_when(epoch, a, false);
    agent.adjust_section_when(epoch, b, section.start_bar, jam::Adjustment::Hold(true));
    until("fresh Hold behind the stale Extend and Stop", || {
        agent.status(|s| s.sections.as_ref().is_some_and(|s| s.held))
    });
    let held = agent.status(|s| s.sections.clone().unwrap());
    assert_eq!(held.switch_bar, section.switch_bar, "stale Extend landed");

    agent.jam_when(epoch, b, false);
    until("fresh Stop", || agent.status(|s| !s.jam));
    agent.jam_when(epoch, initial, true);
    // Heat is processed on the same input queue, including while stopped.
    agent.set_heat(0.75);
    until("input queue drained", || agent.status(|s| s.heat == 0.75));
    assert!(!agent.status(|s| s.jam), "stale Start landed");
}
