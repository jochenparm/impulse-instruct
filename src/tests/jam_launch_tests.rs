// ─── tests/jam_launch_tests.rs ────────────────────────────────────────────────
// A section the jam decided to launch stays with the project it was decided
// in: the band leader's own decision and launch, with another project opened
// in between.  No network.

use std::time::Duration;

use serde_json::json;

use super::*;
use crate::command::apply_tx;
use crate::conductor::spawn;

const WAIT: Duration = Duration::from_secs(5);
const BAR: f64 = 3840.0;

/// Drums (track 0, the Drummer's) playing scene 2 "A"; scene 4 "B" holds clip 3.
fn band() -> Transaction {
    Transaction {
        author: Author::User,
        label: "band".into(),
        at: At::Now,
        cmds: serde_json::from_value(json!([
            { "cmd": "add_track", "name": "Drums", "role": "drums" },
            { "cmd": "add_clip", "track": 0, "launch": true },
            { "cmd": "add_scene", "name": "A" },
            { "cmd": "set_scene_clip", "scene": 2, "track": 0, "clip": 1 },
            { "cmd": "add_clip", "track": 0 },
            { "cmd": "add_scene", "name": "B" },
            { "cmd": "set_scene_clip", "scene": 4, "track": 0, "clip": 3 },
            { "cmd": "set_owner", "track": 0, "owner": "Drummer" },
            { "cmd": "play" },
        ]))
        .unwrap(),
    }
}

fn landed(leader: &Leader) -> Option<Option<u64>> {
    let launching = leader.jam.as_ref()?.launching.as_ref()?;
    launching.landing.get().copied()
}

#[test]
fn a_launch_decided_before_another_project_opened_never_lands_there() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    conductor
        .submit(band())
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    // The last bar of a four-bar section whose next one, scene 4, is ready.
    conductor.shared().clock.set(true, 3.0 * BAR + 10.0);
    let (done, _finished) = unbounded();
    let status = Arc::new(Mutex::new(Status::default()));
    let outside = Outside::new(None, "/nonexistent".into());
    let mut leader = Leader::new(
        conductor.clone(),
        Registry::default(),
        models(true),
        outside,
        status.clone(),
        done,
    );
    leader.jam = Some(Jam {
        epoch: conductor.view().epoch(),
        state: JamState {
            section_bars: 4,
            next: Next::Ready,
            ..JamState::default()
        },
        next_scene: Some(SceneId(4)),
        ..Jam::default()
    });
    let (directives, clock, decided_on) = leader.decide().unwrap();
    assert_eq!(directives, [Directive::Launch { at_bar: 4 }]);

    // Project B opens before the launch is sent; it has the same ids.
    let other = apply_tx(Session::default(), &band(), 0).unwrap().session;
    conductor
        .open(other, Vec::new(), Author::User, "Open B")
        .recv_timeout(WAIT)
        .unwrap();
    conductor.shared().clock.set(false, 0.0);
    let before = conductor.view();
    for directive in directives {
        leader.carry_out(directive, &clock, &decided_on);
    }
    let started = Instant::now();
    while landed(&leader).is_none() {
        assert!(started.elapsed() < WAIT, "the conductor never answered");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(landed(&leader), Some(None), "the launch was applied");
    let after = conductor.view();
    assert_eq!(after.session.project.rev, before.session.project.rev);
    assert_eq!(
        after.session.project.tracks[0].timeline,
        before.session.project.tracks[0].timeline
    );

    // A decision on B's view by A's jam sends nothing.
    let jam = leader.jam.as_mut().unwrap();
    jam.launching = None;
    jam.next_scene = Some(SceneId(4));
    let clock = JamClock { bar: 7, ..clock };
    leader.carry_out(Directive::Launch { at_bar: 8 }, &clock, &after);
    assert!(leader.jam.as_ref().unwrap().launching.is_none());
}
