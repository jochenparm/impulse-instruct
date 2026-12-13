// ─── tests/jam_launch_tests.rs ────────────────────────────────────────────────
// What the band leader decided for one project stays with it: a section's
// launch and a dismissed player's release, with another project opened in
// between.  No network.

#[path = "jam_control_tests.rs"]
mod controls;

use std::time::Duration;

use serde_json::json;

use super::*;
use crate::agent::schedule::{Directive, JamClock, JamState, Work};
use crate::command::{At, Session, Transaction, apply_tx};
use crate::conductor::spawn;
use crate::model::SceneId;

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

fn leader(conductor: &conductor::Handle) -> Leader {
    let (done, _finished) = unbounded();
    let status = Arc::new(Mutex::new(Status::default()));
    let outside = Outside::new(None, "/nonexistent".into());
    let registry = Registry::default();
    Leader::new(
        conductor.clone(),
        registry,
        models(true),
        outside,
        status,
        done,
    )
}

/// Project B: the band again, under the same ids.
fn open_other(conductor: &conductor::Handle) {
    let other = apply_tx(Session::default(), &band(), 0).unwrap().session;
    conductor
        .open(other, Vec::new(), Author::User, "Open B")
        .recv_timeout(WAIT)
        .unwrap();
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
    let mut leader = leader(&conductor);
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
    open_other(&conductor);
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

#[test]
fn a_player_dismissed_before_another_project_opened_keeps_its_tracks_there() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    conductor
        .submit(band())
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let dismissed_in = conductor.view().epoch();
    let leader = leader(&conductor);
    open_other(&conductor);
    // An empty transaction lands after the release.
    let owner = || {
        let flush = Transaction {
            author: Author::User,
            label: "flush".into(),
            at: At::Now,
            cmds: Vec::new(),
        };
        conductor.submit(flush).recv_timeout(WAIT).unwrap().unwrap();
        conductor.view().session.project.tracks[0].owner.clone()
    };
    // Both projects deliberately have a Drummer at the same track id.
    let here = jam::Dismissal::new(&conductor.view().session.project, "Drummer");
    leader.release(&here, dismissed_in);
    assert_eq!(owner().as_deref(), Some("Drummer"), "released in project B");
    leader.release(&here, conductor.view().epoch());
    assert_eq!(owner(), None);
}

/// The section the leader launches on bar 5 (index 4) as hot as it goes,
/// with `setup` before the band plays and the clock 100 ticks before
/// `line`: where the timeline places it and how long it lasts at 120 BPM.
fn launched(setup: Vec<crate::command::Command>, line: f64) -> (u32, f64) {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let mut band = band();
    let play = band.cmds.len() - 1;
    band.cmds.splice(play..play, setup);
    conductor.submit(band).recv_timeout(WAIT).unwrap().unwrap();
    conductor.shared().clock.set(true, line - 100.0);
    let mut leader = leader(&conductor);
    leader.heat = 1.0;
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
    let (directives, clock, view) = leader.decide().unwrap();
    assert_eq!(directives, [Directive::Launch { at_bar: 4 }]);
    for directive in directives {
        leader.carry_out(directive, &clock, &view);
    }
    let started = Instant::now();
    while landed(&leader).is_none() {
        assert!(started.elapsed() < WAIT, "the conductor never answered");
        std::thread::sleep(Duration::from_millis(10));
    }
    let section = *conductor.view().session.project.tracks[0]
        .timeline
        .last()
        .unwrap();
    (section.start, f64::from(section.len) / 1920.0)
}

#[test]
fn a_section_in_seven_eight_lasts_at_least_thirty_seconds() {
    // The band in 7/8 at 120 BPM: a bar is 1.75 s.
    let (_, seconds) = launched(
        vec![crate::command::Command::SetMeter { num: 7, den: 8 }],
        4.0 * 3360.0,
    );
    assert!(seconds >= 30.0, "{seconds} s");
}

#[test]
fn a_section_that_turns_to_two_four_after_its_first_bar_lasts_thirty_seconds() {
    // Four bars of 4/4 on the timeline; the next section starts on bar 5 in
    // 4/4 and plays 2/4 from bar 6: its bars last 2 s, then 1 s each.
    let setup = serde_json::from_value(json!([
        { "cmd": "set_meter_change", "bar": 6, "num": 2, "den": 4 },
        { "cmd": "place_clip", "clip": 1, "start": 0, "len": 4 * 3840 },
    ]))
    .unwrap();
    let (start, seconds) = launched(setup, 4.0 * BAR);
    assert_eq!(start, 15_360);
    assert!(seconds >= 30.0, "{seconds} s");
}

#[test]
fn a_jam_deadline_uses_the_meter_heard_at_the_line() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    conductor
        .submit(band())
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let clock = &conductor.shared().clock;
    clock.set(true, BAR - 100.0);
    let change = Transaction {
        author: Author::User,
        label: "Shorten bars".into(),
        at: At::NextBar,
        cmds: vec![crate::command::Command::SetMeter { num: 1, den: 4 }],
    };
    let done = conductor
        .submit(change)
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(done.landing_bar, Some(BAR as u64));

    // At 120 BPM six bars end at 12 seconds in 4/4, but at 3 seconds in 1/4.
    let due = crate::agent::Due {
        switch: Arc::new(6.into()),
        before: 0,
    };
    let near = |tick| {
        clock.set_anchor(crate::conductor::Anchor {
            at: Instant::now(),
            tick,
            rate: 1920.0,
            end: None,
        });
        due.too_near(&conductor)
    };
    assert!(!near(0.0));
    assert!(near(BAR));
}

#[test]
fn a_held_section_has_no_line_for_a_part_or_a_touch_to_meet() {
    // A one-bar loop at 120 BPM ramping to 90 BPM by tick 1920, playing.
    let mut session = Session::default();
    for cmd in [
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"A"}),
        json!({"cmd":"place_clip","clip":1,"start":0,"len":3840}),
        json!({"cmd":"set_loop_region","region":{"start":0,"end":3840}}),
        json!({"cmd":"set_tempo_change","tick":1920,"bpm":90.0,"ramp":true}),
        json!({"cmd":"play"}),
    ] {
        let cmd = serde_json::from_value(cmd).unwrap();
        session = crate::command::apply(session, &cmd, &Author::User, 0)
            .unwrap()
            .0;
    }
    let conductor = spawn(session, Box::new(|_| true)).0;
    conductor
        .shared()
        .clock
        .set_anchor(crate::conductor::Anchor {
            at: Instant::now(),
            tick: 0.0,
            rate: 1920.0,
            end: None,
        });
    let jam = Jam {
        state: JamState {
            held: true,
            ..JamState::default()
        },
        ..Jam::default()
    };
    jam.update_due();
    // A part for the next section, and a touch two bars before its line.
    for before in [0, crate::agent::schedule::TOUCH_CLEARANCE] {
        let due = crate::agent::turns::Due {
            switch: jam.due.clone(),
            before,
        };
        let conductor = conductor.clone();
        let (answer, answered) = unbounded();
        std::thread::spawn(move || answer.send(due.too_near(&conductor)));
        let near = answered.recv_timeout(Duration::from_secs(1));
        assert_eq!(near.ok(), Some(false), "{before} bars before the line");
    }
}

#[path = "jam_restart_tests.rs"]
mod restart;
