// ─── tests/conductor_tests.rs ────────────────────────────────────────────────
// The conductor applies transactions, keeps undo and the log, and lands
// bar-line transactions on the bar.  These tests play the clock's part by
// writing its position themselves.

use std::time::Duration;

use crate::command::{At, Author, Command, Created, Refusal, Session, Transaction};
use crate::conductor::{ClockMsg, ClockPorts, Handle, next_bar, spawn};
use crate::model::{ClipId, LockTarget, TrackId};

const WAIT: Duration = Duration::from_secs(2);

fn tx(author: Author, at: At, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author,
        label: "test".into(),
        at,
        cmds,
    }
}

/// A conductor with track 0 and its playing one-bar clip 1.
fn started() -> (Handle, ClockPorts) {
    let (handle, ports, _) = spawn(Session::default(), Box::new(|_| true));
    let setup = tx(
        Author::User,
        At::Now,
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: None,
                notes: None,
                launch: Some(true),
            },
        ],
    );
    let done = handle.submit(setup).recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(
        done.created,
        [Created::Track(TrackId(0)), Created::Clip(ClipId(1))]
    );
    (handle, ports)
}

/// The latest snapshot the conductor handed to the clock.
fn last_snapshot(
    ports: &mut ClockPorts,
) -> Option<Box<crate::sequencer::render::PlaybackSnapshot>> {
    let mut last = None;
    while let Ok(msg) = ports.from_conductor.pop() {
        if let ClockMsg::Snapshot(snap) = msg {
            last = Some(snap);
        }
    }
    last
}

#[test]
fn bar_lines_are_found_strictly_ahead() {
    assert_eq!(next_bar(0.0, 3840), 3840);
    assert_eq!(next_bar(3839.9, 3840), 3840);
    assert_eq!(next_bar(3840.0, 3840), 7680);
}

#[test]
fn a_transaction_is_applied_published_and_logged() {
    let (handle, mut ports) = started();
    let view = handle.view();
    assert_eq!(view.session.project.rev, 1);
    assert_eq!(view.session.project.tracks[0].name, "Bass");
    assert_eq!(view.undo.as_deref(), Some("test"));
    assert_eq!(view.log.len(), 1);
    let snap = last_snapshot(&mut ports).unwrap();
    assert_eq!(snap.tracks.len(), 1);
    assert_eq!(snap.switch_at, None);
}

#[test]
fn a_refused_transaction_changes_nothing_and_says_why() {
    let (handle, _ports) = started();
    let outcome = handle
        .submit(tx(
            Author::Api,
            At::Now,
            vec![Command::Lock {
                target: LockTarget::Track(TrackId(0)),
            }],
        ))
        .recv_timeout(WAIT)
        .unwrap();
    assert_eq!(outcome.unwrap_err(), Refusal::UserOnly);
    let view = handle.view();
    assert_eq!(view.session.project.rev, 1);
    assert_eq!(view.log.len(), 1);
}

#[test]
fn undo_and_redo_move_to_new_revisions() {
    let (handle, _ports) = started();
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::SetTempo { bpm: 90.0 }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(
        handle.undo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("test")
    );
    let view = handle.view();
    assert_eq!(view.session.project.tempo.bpm, 120.0);
    assert_eq!(view.session.project.rev, 3, "undo is a new revision");
    assert_eq!(
        handle.redo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("test")
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 90.0);
    assert_eq!(handle.view().session.project.rev, 4);
    // The next edit continues from there.
    let done = handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::SetSwing { swing: 0.5 }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(done.rev, 5);
}

#[test]
fn a_bar_line_transaction_applies_at_once_while_stopped() {
    let (handle, _ports) = started();
    let done = handle
        .submit(tx(
            Author::User,
            At::NextBar,
            vec![Command::SetTempo { bpm: 100.0 }],
        ))
        .recv_timeout(WAIT)
        .unwrap();
    assert!(done.is_ok());
}

#[test]
fn a_bar_line_transaction_waits_for_its_bar_and_switches_on_it() {
    let (handle, mut ports) = started();
    // Playing at 120 BPM: a bar is 2 s.  Far from the next bar line ...
    handle.shared().clock.set(true, 1000.0);
    let outcome = handle.submit(tx(
        Author::Agent("Producer".into()),
        At::NextBar,
        vec![Command::SetTempo { bpm: 128.0 }],
    ));
    assert!(
        outcome.recv_timeout(Duration::from_millis(100)).is_err(),
        "applied too early"
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
    last_snapshot(&mut ports);
    // ... then 100 ms before it (ticks: 0.1 s × 1920 ticks/s = 192).
    handle.shared().clock.set(true, 3840.0 - 192.0);
    let done = outcome.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(done.rev, 2);
    let snap = last_snapshot(&mut ports).unwrap();
    assert_eq!(snap.switch_at, Some(3840));
    assert_eq!(snap.tempo.bpm, 128.0);
}

#[test]
fn locks_are_checked_when_a_bar_line_transaction_lands() {
    let (handle, _ports) = started();
    handle.shared().clock.set(true, 1000.0);
    let agent = handle.submit(tx(
        Author::Agent("Producer".into()),
        At::NextBar,
        vec![Command::WriteNotes {
            clip: ClipId(1),
            notes: vec![],
        }],
    ));
    // The user locks the clip while the agent's change waits.
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::Lock {
                target: LockTarget::Clip(ClipId(1)),
            }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    handle.shared().clock.set(true, 3840.0 - 192.0);
    let outcome = agent.recv_timeout(WAIT).unwrap();
    assert_eq!(
        outcome.unwrap_err(),
        Refusal::Locked(LockTarget::Clip(ClipId(1)))
    );
}

#[test]
fn play_and_stop_reach_the_clock() {
    let (handle, mut ports) = started();
    handle.user("Play", Command::Play);
    handle.user("Stop", Command::Stop);
    let deadline = std::time::Instant::now() + WAIT;
    let mut seen = Vec::new();
    while seen.len() < 2 && std::time::Instant::now() < deadline {
        match ports.from_conductor.pop() {
            Ok(ClockMsg::Play { from_tick }) => seen.push(format!("play {from_tick}")),
            Ok(ClockMsg::Stop) => seen.push("stop".to_string()),
            Ok(ClockMsg::Snapshot(_)) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert_eq!(seen, ["play 0", "stop"]);
}
