// ─── tests/history_tests.rs ──────────────────────────────────────────────────
// Labelled undo and redo.

use crate::command::Author;
use crate::history::History;

fn three_changes() -> History<i32> {
    let mut h = History::new(50);
    h.push("first", 100);
    h.push("second", 110);
    h.push("third", 120);
    h
}

#[test]
fn empty_history_has_one_slot_and_nothing_to_undo() {
    let h: History<i32> = History::new(50);
    assert_eq!(h.total_slots(), 1);
    assert_eq!(h.current_index(), 0);
    assert!(!h.can_undo());
    assert!(!h.can_redo());
    assert_eq!(h.undo_label(), None);
}

#[test]
fn undo_returns_the_state_before_the_change_with_its_label() {
    let mut h = three_changes();
    assert_eq!(h.undo_label(), Some("third"));
    let back = h.undo(130).unwrap();
    assert_eq!((back.label.as_str(), back.state), ("third", 120));
    assert_eq!(h.redo_label(), Some("third"));
    let again = h.redo(120).unwrap();
    assert_eq!((again.label.as_str(), again.state), ("third", 130));
    assert_eq!(h.undo_label(), Some("third"));
}

#[test]
fn labels_list_done_and_undone_changes_in_order() {
    let mut h = three_changes();
    h.undo(130);
    let (labels, in_effect) = h.labels();
    assert_eq!(labels, ["first", "second", "third"]);
    assert_eq!(in_effect, 2);
}

#[test]
fn depth_drops_the_oldest_change() {
    let mut h = History::new(2);
    h.push("a", 1);
    h.push("b", 2);
    h.push("c", 3);
    assert_eq!(h.labels().0, ["b", "c"]);
}

#[test]
fn scrub_walks_back_and_forward_and_clamps() {
    let mut h = three_changes();
    assert!(h.scrub_to(3, 130).is_none());
    assert_eq!(h.scrub_to(0, 130), Some(100));
    assert!(!h.can_undo());
    assert_eq!(h.scrub_to(99, 100), Some(130));
    assert!(!h.can_redo());
}

#[test]
fn a_change_after_undo_clears_redo() {
    let mut h = three_changes();
    let back = h.undo(130).unwrap().state;
    assert!(h.can_redo());
    h.push("other", back);
    assert!(!h.can_redo());
}

#[test]
fn the_conductor_goes_to_a_step_as_one_new_revision() {
    use crate::command::{At, Command, Session, Transaction};
    use std::time::Duration;
    let wait = Duration::from_secs(2);
    let (handle, _ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    for bpm in [90.0, 100.0, 110.0] {
        let tx = Transaction {
            author: Author::User,
            label: format!("tempo {bpm}"),
            at: At::Now,
            cmds: vec![Command::SetTempo { bpm }],
        };
        handle.submit(tx).recv_timeout(wait).unwrap().unwrap();
    }
    let before = handle.view();
    let [first, _, third] = [0, 1, 2].map(|i| chip_request(&before, i));
    assert_eq!(
        handle.go_to(first).recv_timeout(wait).unwrap().as_deref(),
        Some("go to tempo 90")
    );
    let view = handle.view();
    assert_eq!(
        (view.history_cursor, view.history.clone()),
        (1, before.history.clone())
    );
    assert_eq!(view.session.project.tempo.bpm, 90.0);
    assert_eq!(view.session.project.rev, before.session.project.rev + 1);
    assert_eq!(
        handle.go_to(first).recv_timeout(wait).unwrap(),
        None,
        "nothing moved"
    );
    assert_eq!(
        handle.redo().recv_timeout(wait).unwrap().as_deref(),
        Some("tempo 100")
    );
    handle.go_to(third).recv_timeout(wait).unwrap();
    assert_eq!(handle.view().session.project.tempo.bpm, 110.0);
    // A request from a window that still shows another project moves nothing.
    let stale = handle.in_epoch(before.epoch() + 1);
    assert_eq!(stale.go_to(first).recv_timeout(wait).unwrap(), None);
    assert_eq!(handle.view().history_cursor, 3);
}

/// What a history chip sends when clicked: the step it shows.
fn chip_request(view: &crate::conductor::View, index: usize) -> u64 {
    view.history[index].id
}

#[test]
fn a_move_publishes_immediately_and_replies_when_its_editor_is_ready() {
    use crate::command::{At, Command, Session, Transaction};
    use crate::conductor::{CursorAction, CursorStatus, spawn};
    use std::time::Duration;

    let wait = Duration::from_secs(2);
    let (handle, _ports, _thread) = spawn(Session::default(), Box::new(|_| true));
    let (entered, editor) = crossbeam_channel::unbounded();
    handle.after_cursor(Box::new(move |epoch, cursor, done| {
        entered.send((epoch, cursor, done)).unwrap();
    }));
    handle
        .submit(Transaction {
            author: Author::User,
            label: "Tempo 91".into(),
            at: At::Now,
            cmds: vec![Command::SetTempo { bpm: 91.0 }],
        })
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
    let source = handle.view();
    assert_eq!(source.cursor_status, CursorStatus::Ready);
    assert_eq!(source.cursor_started_ns, 0);
    let before = km_ipc::handover::now_ns();
    let undone = handle.undo();
    let (epoch, cursor, done) = editor.recv_timeout(wait).unwrap();
    let destination = handle.view();
    assert_ne!(destination.current_step, source.current_step);
    assert_eq!(destination.cursor_status, CursorStatus::Restoring);
    assert!((before..=km_ipc::handover::now_ns()).contains(&destination.cursor_started_ns));
    assert_eq!(
        (epoch, cursor),
        (destination.epoch(), destination.cursor_revision)
    );
    assert!(matches!(
        undone.try_recv(),
        Err(crossbeam_channel::TryRecvError::Empty)
    ));
    // A refused second Undo must complete while the first editor reply is outstanding.
    assert_eq!(
        handle
            .move_history(CursorAction::Undo)
            .recv_timeout(wait)
            .unwrap(),
        Ok(None)
    );
    assert!(editor.is_empty());
    assert_eq!(handle.view().cursor_status, CursorStatus::Restoring);
    assert_eq!(
        handle.view().cursor_started_ns,
        destination.cursor_started_ns
    );
    done(Ok(()));
    assert_eq!(
        undone.recv_timeout(wait).unwrap().as_deref(),
        Some("Tempo 91")
    );

    assert_eq!(handle.view().cursor_status, CursorStatus::Ready);
    assert_eq!(
        handle.view().cursor_started_ns,
        destination.cursor_started_ns
    );
    let before_redo = km_ipc::handover::now_ns();
    let redone = handle.move_history(CursorAction::Redo);
    let (_, _, done) = editor.recv_timeout(wait).unwrap();
    assert!(handle.view().cursor_started_ns >= before_redo);
    done(Err("editor stopped".into()));
    assert_eq!(
        redone.recv_timeout(wait).unwrap(),
        Err("editor stopped".into())
    );
    assert_eq!(handle.view().current_step, source.current_step);
    assert_eq!(handle.view().cursor_status, CursorStatus::Failed);
    assert_eq!(
        handle.view().history_notice.as_deref(),
        Some("editor stopped")
    );
}

#[test]
fn editor_completion_belongs_only_to_its_history_move_and_project() {
    use crate::command::{At, Command, Session, Transaction};
    use crate::conductor::{CursorAction, CursorStatus, spawn};
    use std::time::Duration;

    let wait = Duration::from_secs(2);
    let (h, _ports, _thread) = spawn(Session::default(), Box::new(|_| true));
    h.user("Tempo", Command::SetTempo { bpm: 91.0 });
    h.undo().recv_timeout(wait).unwrap().unwrap();
    assert_eq!(h.view().cursor_status, CursorStatus::Ready);

    let (entered, editor) = crossbeam_channel::unbounded();
    h.after_cursor(Box::new(move |_, _, done| entered.send(done).unwrap()));
    let first = h.move_history(CursorAction::Redo);
    let older = editor.recv_timeout(wait).unwrap();
    let second = h.move_history(CursorAction::Undo);
    let newer = editor.recv_timeout(wait).unwrap();
    let superseded = h
        .view()
        .history_notice
        .clone()
        .expect("earlier move superseded");
    assert!(superseded.contains("pending plugin edits"));
    let started = h.view().cursor_started_ns;
    h.submit(Transaction {
        author: Author::User,
        label: "Tempo".into(),
        at: At::Now,
        cmds: vec![Command::SetTempo { bpm: 105.0 }],
    })
    .recv_timeout(wait)
    .unwrap()
    .unwrap();
    older(Err("another step was selected".into()));
    assert_eq!(
        first.recv_timeout(wait).unwrap().unwrap_err(),
        "another step was selected"
    );
    assert_eq!(h.view().cursor_status, CursorStatus::Restoring);
    assert_eq!(
        h.view().history_notice.as_deref(),
        Some(superseded.as_str())
    );
    assert_eq!(h.view().cursor_started_ns, started);

    h.open(Session::default(), vec![], Author::User, "replacement")
        .recv_timeout(wait)
        .unwrap();
    assert_eq!(h.view().cursor_status, CursorStatus::Ready);
    assert_eq!(h.view().cursor_started_ns, 0);
    let notice = h.view().history_notice.clone().unwrap();
    assert!(notice.contains("pending plugin edits"));
    newer(Err("old editor stopped".into()));
    assert_eq!(
        second.recv_timeout(wait).unwrap().unwrap_err(),
        "old editor stopped"
    );
    assert_eq!(h.view().cursor_status, CursorStatus::Ready);
    assert_eq!(h.view().history_notice.as_deref(), Some(notice.as_str()));
    h.open(Session::default(), vec![], Author::User, "next")
        .recv_timeout(wait)
        .unwrap();
    assert!(h.view().history_notice.is_none());
}

#[test]
fn a_step_on_another_line_is_reachable_until_its_snapshot_is_evicted() {
    use crate::command::{At, Command, Session, Transaction};
    use std::time::Duration;
    let wait = Duration::from_secs(2);
    let (handle, _ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let tempo = |bpm: f64| {
        let tx = Transaction {
            author: Author::Api,
            label: format!("tempo {bpm}"),
            at: At::Now,
            cmds: vec![Command::SetTempo { bpm }],
        };
        handle.submit(tx).recv_timeout(wait).unwrap().unwrap();
    };
    for bpm in [90.0, 100.0, 110.0] {
        tempo(bpm);
    }
    // The window shows the third step; meanwhile another writer undoes it
    // and makes a new one in its place, then undoes twice.
    let held = chip_request(&handle.view(), 2);
    handle.undo().recv_timeout(wait).unwrap();
    tempo(130.0);
    handle.undo().recv_timeout(wait).unwrap();
    handle.undo().recv_timeout(wait).unwrap();
    let before = handle.view();
    assert_eq!(
        handle.go_to(held).recv_timeout(wait).unwrap().as_deref(),
        Some("go to tempo 110")
    );
    let moved = handle.view();
    assert_eq!(moved.session.project.rev, before.session.project.rev + 1);
    assert_eq!(moved.session.project.tempo.bpm, 110.0);
    assert_eq!(moved.current_step, held);
    assert!(
        moved
            .history_tree
            .iter()
            .any(|step| !step.on_line && step.label == "tempo 130")
    );
    assert_eq!(
        moved
            .history_tree
            .iter()
            .find(|step| step.label == "tempo 100")
            .unwrap()
            .branches,
        1
    );

    // Steps past the retention cap push the held first one out.
    let held = chip_request(&handle.view(), 0);
    for n in 0..200 {
        tempo(60.0 + f64::from(n));
    }
    let before = handle.view();
    assert_eq!(handle.go_to(held).recv_timeout(wait).unwrap(), None);
    assert_eq!(
        handle.view().session.project.rev,
        before.session.project.rev
    );
}

#[test]
fn an_attached_journal_keeps_a_cold_step_and_explains_why_it_cannot_move() {
    use crate::command::{Command, Session};
    use crate::conductor::{CursorAction, spawn};
    use std::time::Duration;

    let wait = Duration::from_secs(3);
    let (handle, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let (journal, events) = crossbeam_channel::unbounded();
    handle.attach_journal(journal);
    for n in 0..202 {
        let tx = super::journal_tests::tx_by(
            Author::User,
            "Tempo",
            vec![Command::SetTempo {
                bpm: 60.0 + f64::from(n),
            }],
        );
        handle.submit(tx).recv_timeout(wait).unwrap().unwrap();
    }
    let before = handle.view();
    let cold = before
        .history_tree
        .iter()
        .find(|step| !step.has_snapshot)
        .unwrap()
        .id;
    let moved = handle.move_history(CursorAction::GoTo(cold));
    loop {
        if let crate::projects::journal::JournalEvent::LoadStep(id, reply) =
            events.recv_timeout(wait).unwrap()
        {
            assert_eq!(id, cold);
            reply(Err("snapshot unavailable".into()));
            break;
        }
    }
    let reason = moved.recv_timeout(wait).unwrap().unwrap_err();
    assert!(reason.contains("snapshot unavailable"));
    assert!(reason.contains(&format!("step {cold}")), "{reason}");
    let after = handle.view();
    assert_eq!(after.history_notice.as_deref(), Some(reason.as_str()));
    assert_eq!(after.current_step, before.current_step);
    assert_eq!(after.session.project.rev, before.session.project.rev);
}

#[test]
fn replacing_redo_after_undo_to_the_depth_limit_keeps_the_parent() {
    let mut h = History::new(2);
    h.push_by(Author::Api, "first", 0);
    h.push_by(Author::Mcp, "second", 1);
    h.push_by(Author::Osc, "third", 2);
    let steps = h.steps();
    let second = &steps[0];
    let third = &steps[1];
    assert_eq!(second.author, Author::Mcp);
    assert_eq!(third.parent, Some(second.id));

    // The oldest reachable state is after "first", whose snapshot was evicted.
    assert_eq!(h.scrub_to(0, 3), Some(1));
    h.push_by(Author::Agent("Bass".into()), "replacement", 1);
    let replaced = h.steps();
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].parent, second.parent);
    assert!(replaced[0].parent.is_some());
    assert!(replaced[0].id > third.id);
    assert_eq!(replaced[0].author, Author::Agent("Bass".into()));
    assert_eq!(replaced[0].label, "replacement");
    assert_eq!(h.current_index(), 1);
    assert!(!h.can_redo());
}

#[test]
fn undoing_an_agent_card_cannot_take_back_a_later_edit() {
    use crate::{
        command::{At, Command, Session, Transaction},
        conductor,
    };
    use std::time::Duration;
    let (handle, _, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let edit = |author, label: &str, bpm| {
        handle
            .submit(Transaction {
                author,
                label: label.into(),
                at: At::Now,
                cmds: vec![Command::SetTempo { bpm }],
            })
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap()
            .rev
    };
    let revision = edit(Author::Agent("Producer".into()), "Slow down", 105.0);
    edit(Author::User, "Speed up", 125.0);
    assert_eq!(
        handle
            .undo_when_at(Some(revision))
            .recv_timeout(Duration::from_secs(3))
            .unwrap(),
        None
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 125.0);
    let current = handle.view().session.project.rev;
    assert_eq!(
        handle
            .undo_when_at(Some(current))
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .as_deref(),
        Some("Speed up")
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 105.0);
}

#[test]
fn guarded_agent_card_undo_refuses_a_later_deferred_sound() {
    use crate::command::{Command, Session};
    use crate::conductor::spawn;
    use crate::engine::supervisor::{SettledState, SlotKey};
    use crate::model::TrackId;
    use crate::projects::journal::{JournalEvent, LARGE_STATE_BYTES};
    use std::{sync::Arc, time::Duration};

    let wait = Duration::from_secs(3);
    let (handle, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let (journal, events) = crossbeam_channel::unbounded();
    handle.attach_journal(journal);
    handle.sound_engine(7);
    let submit = |author, label, commands| {
        handle
            .submit(super::journal_tests::tx_by(author, label, commands))
            .recv_timeout(wait)
            .unwrap()
            .unwrap()
    };
    submit(
        Author::User,
        "Add synth",
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("synth".into()),
            },
        ],
    );
    let agent = submit(
        Author::Agent("Producer".into()),
        "Slow down",
        vec![Command::SetTempo { bpm: 105.0 }],
    );
    let shown = handle.view();
    assert_eq!(shown.undo.as_deref(), Some("Slow down"));

    let bytes = vec![2; LARGE_STATE_BYTES + 1];
    let slot = SlotKey::Instrument { track: TrackId(0) };
    handle.settled_sound(SettledState {
        engine_instance: 7,
        epoch: shown.epoch(),
        revision: agent.rev,
        sequence: 1,
        slot,
        slot_instance: 1,
        plugin: "synth".into(),
        previous: Some(Arc::from([1u8])),
        bytes: None,
        deferred: Some(Arc::from(bytes.as_slice())),
    });

    let result = handle
        .undo_when_at(Some(agent.rev))
        .recv_timeout(wait)
        .unwrap();
    let view = handle
        .prepare_boundary(Some(shown.epoch()))
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
    assert_eq!(view.session.project.tempo.bpm, 105.0);
    assert_eq!(
        (
            result.as_deref(),
            view.undo.as_deref(),
            view.redo.as_deref()
        ),
        (None, Some("Sound of Bass (1 change)"), None),
        "the card must refuse an intervening sound change and keep it applied"
    );
    let saved = events
        .try_iter()
        .find_map(|e| match e {
            JournalEvent::Landed {
                step: Some(step), ..
            } if step.id == view.current_step => step.sounds,
            _ => None,
        })
        .unwrap();
    assert_eq!(saved.seeds(), vec![(slot, "synth".to_owned(), bytes)]);
}

#[test]
fn a_deferred_sound_arriving_during_a_cold_move_stays_on_its_source() {
    use crate::command::{Command, Session};
    use crate::conductor::{CursorAction, history::Snapshot, spawn};
    use crate::engine::supervisor::{SettledState, SlotKey};
    use crate::model::TrackId;
    use crate::projects::journal::{JournalEvent, LARGE_STATE_BYTES};
    use std::{sync::Arc, time::Duration};

    let wait = Duration::from_secs(5);
    let (handle, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let (journal, events) = crossbeam_channel::unbounded();
    handle.attach_journal(journal);
    handle.sound_engine(1);
    let edit = |label: &str, cmds: Vec<Command>| {
        handle
            .submit(super::journal_tests::tx_by(Author::User, label, cmds))
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
    };
    let track = TrackId(0);
    let slot = SlotKey::Instrument { track };
    edit(
        "Bass",
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::SetInstrument {
                track,
                plugin: Some("synth".into()),
            },
        ],
    );
    let settle = |sequence, bytes, deferred| {
        let view = handle.view();
        handle.settled_sound(SettledState {
            engine_instance: 1,
            sequence,
            epoch: view.epoch(),
            revision: view.session.project.rev,
            slot,
            slot_instance: 1,
            plugin: "synth".into(),
            previous: None,
            bytes,
            deferred,
        });
        // A FIFO acknowledgement without a storage boundary or revision change.
        handle.set_closing(false).recv_timeout(wait).unwrap();
    };
    settle(1, Some(vec![1]), None);
    let cold = handle.view();
    let snapshot = Snapshot::new(cold.session.project.clone(), cold.history_sounds.seeds());
    assert_eq!(cold.history_sounds.seeds()[0].2, [1]);
    for n in 0..=crate::conductor::UNDO_DEPTH {
        edit(
            "Tempo",
            vec![Command::SetTempo {
                bpm: 100.0 + (n % 40) as f64,
            }],
        );
    }

    let from = handle.view().current_step;
    let going = handle.move_history(CursorAction::GoTo(cold.current_step));
    let load = loop {
        if let JournalEvent::LoadStep(id, done) = events.recv_timeout(wait).unwrap() {
            assert_eq!(id, cold.current_step);
            break done;
        }
    };
    settle(2, None, Some(Arc::from(vec![7; LARGE_STATE_BYTES + 1])));
    load(Ok(snapshot));
    let reason = going.recv_timeout(wait).unwrap().unwrap_err();
    assert!(reason.contains("Another edit landed"), "{reason}");
    let captured = handle.view();
    let step = captured
        .history_tree
        .iter()
        .find(|step| step.id == captured.current_step)
        .unwrap();
    assert_eq!(step.parent, Some(from));
    assert_eq!(
        captured.history_sounds.seeds()[0].2,
        vec![7; LARGE_STATE_BYTES + 1]
    );
}
