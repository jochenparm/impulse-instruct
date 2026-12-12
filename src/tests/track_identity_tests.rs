// ─── tests/track_identity_tests.rs ───────────────────────────────────────────
// A track's allocation: kept by every edit and history step, new for a new
// track under any id, shared by both sides of a queued bar and by a queued
// track from queueing to landing, never saved.

use std::sync::Arc;
use std::time::Duration;

use super::conductor_tests::wait_for_view;
use crate::command::{At, Author, Command, Created, Session, Transaction};
use crate::conductor::{Handle, spawn};
use crate::model::{Project, Role, Track, TrackId};

const WAIT: Duration = Duration::from_secs(2);

fn tx(at: At, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author: Author::User,
        label: "test".into(),
        at,
        cmds,
    }
}

fn submit(h: &Handle, at: At, cmds: Vec<Command>) -> Vec<Created> {
    h.submit(tx(at, cmds))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap()
        .created
}

fn add(name: &str) -> Command {
    Command::AddTrack {
        name: name.into(),
        role: None,
    }
}

fn track(h: &Handle, id: TrackId) -> Arc<Track> {
    h.view().session.project.track(id).unwrap().clone()
}

#[test]
fn a_track_keeps_its_allocation_through_edits_undo_and_redo() {
    let (h, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let id = TrackId(0);
    submit(&h, At::Now, vec![add("Bass")]);
    let original = track(&h, id);
    submit(
        &h,
        At::Now,
        vec![
            Command::RenameTrack {
                track: id,
                name: "Low end".into(),
            },
            Command::SetRole {
                track: id,
                role: Role::Bass,
            },
            Command::AddClip {
                track: id,
                name: None,
                bars: None,
                notes: None,
                launch: None,
            },
        ],
    );
    let edited = track(&h, id);
    assert_ne!(*edited, *original);
    assert!(Arc::ptr_eq(&edited.allocation, &original.allocation));

    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert!(Arc::ptr_eq(&track(&h, id).allocation, &original.allocation));
    h.redo().recv_timeout(WAIT).unwrap().unwrap();
    assert!(Arc::ptr_eq(&track(&h, id).allocation, &original.allocation));
    let project = h.view().session.project.clone();
    assert_eq!(
        project.track_by_allocation(&original.allocation),
        Some(&edited)
    );
}

#[test]
fn a_new_track_under_an_undone_id_is_another_track() {
    let (h, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let id = TrackId(0);
    submit(&h, At::Now, vec![add("Keys")]);
    let first = track(&h, id);
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(submit(&h, At::Now, vec![add("Keys")]), [Created::Track(id)]);
    let replacement = track(&h, id);
    assert_eq!(*replacement, *first, "the same id, name and role");
    assert!(!Arc::ptr_eq(&replacement.allocation, &first.allocation));
    let project = h.view().session.project.clone();
    assert!(project.track_by_allocation(&first.allocation).is_none());
    assert_eq!(
        project.track_by_allocation(&replacement.allocation),
        Some(&replacement)
    );
}

#[test]
fn an_immediate_track_is_one_track_on_both_sides_of_a_queued_bar() {
    let (h, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    submit(&h, At::Now, vec![add("Drums"), add("Bass"), Command::Play]);
    h.shared().clock.set(true, 3648.0);
    assert_eq!(
        submit(&h, At::NextBar, vec![add("Later")]),
        [Created::Track(TrackId(2))]
    );
    submit(&h, At::Now, vec![add("Now")]);

    let view = h.view();
    let (current, prepared) = (view.project_at(3648.0), view.project_at(3840.0));
    let named = |project: &crate::model::Project, name: &str| {
        let t = project.tracks.iter().find(|t| t.name == name).unwrap();
        (t.id, t.allocation.clone())
    };
    let (now_id, now) = named(current, "Now");
    let (prepared_now_id, prepared_now) = named(prepared, "Now");
    let (later_id, later) = named(prepared, "Later");
    assert_eq!(
        (now_id, later_id, prepared_now_id),
        (TrackId(2), TrackId(2), TrackId(3))
    );
    assert!(Arc::ptr_eq(&now, &prepared_now));
    assert!(!Arc::ptr_eq(&now, &later));
    assert!(current.track_by_allocation(&later).is_none());
    assert_eq!(prepared.track_by_allocation(&now).unwrap().id, TrackId(3));
    assert_eq!(current.track_by_allocation(&now).unwrap().id, TrackId(2));
}

#[test]
fn a_saved_track_leaves_its_allocation_behind() {
    let track = Track::new(TrackId(4), "Pad".into(), Role::Pad);
    let saved = serde_json::to_value(&track).unwrap();
    assert!(saved.get("allocation").is_none());
    let loaded: Track = serde_json::from_value(saved).unwrap();
    assert_eq!(loaded, track);
    assert!(!Arc::ptr_eq(&loaded.allocation, &track.allocation));
}

/// Two tracks, playing, a bar ahead of the next bar line: "Later" waits for it.
fn later_queued(
    h: &Handle,
) -> crossbeam_channel::Receiver<Result<crate::conductor::Done, crate::command::Refusal>> {
    submit(h, At::Now, vec![add("Drums"), add("Bass"), Command::Play]);
    h.shared().clock.set(true, 1000.0);
    let queued = h.submit(tx(At::NextBar, vec![add("Later")]));
    wait_for_view(h, |v| v.upcoming.is_some());
    queued
}

fn later(project: &Project) -> Arc<()> {
    let t = project.tracks.iter().find(|t| t.name == "Later").unwrap();
    t.allocation.clone()
}

#[test]
fn a_queued_track_keeps_one_allocation_from_queueing_to_landing() {
    let (h, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let queued = later_queued(&h);
    let token = later(&h.view().upcoming.as_ref().unwrap().project);
    // Each immediate edit publishes the prepared project again.
    for name in ["Kick", "Snare"] {
        let rename = Command::RenameTrack {
            track: TrackId(0),
            name: name.into(),
        };
        submit(&h, At::Now, vec![rename]);
        let view = h.view();
        assert_eq!(view.session.project.track(TrackId(0)).unwrap().name, name);
        assert!(Arc::ptr_eq(
            &later(&view.upcoming.as_ref().unwrap().project),
            &token
        ));
    }
    h.shared().clock.set(true, 3648.0);
    let done = queued.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(done.created, [Created::Track(TrackId(2))]);
    assert!(Arc::ptr_eq(&later(&h.view().session.project), &token));
}

#[test]
fn a_queued_track_moved_to_another_id_by_an_immediate_one_is_still_itself() {
    let (h, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    let queued = later_queued(&h);
    let token = later(&h.view().upcoming.as_ref().unwrap().project);
    assert_eq!(
        submit(&h, At::Now, vec![add("Now")]),
        [Created::Track(TrackId(2))]
    );

    let view = h.view();
    assert!(view.session.project.track_by_allocation(&token).is_none());
    let prepared = &view.upcoming.as_ref().unwrap().project;
    let shown = prepared.track_by_allocation(&token).unwrap();
    assert_eq!((shown.id, shown.name.as_str()), (TrackId(3), "Later"));

    h.shared().clock.set(true, 3648.0);
    let done = queued.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(done.created, [Created::Track(TrackId(3))]);
    let view = h.view();
    assert!(
        view.project_at(3648.0)
            .track_by_allocation(&token)
            .is_none()
    );
    let landed = view.project_at(3840.0).track_by_allocation(&token).unwrap();
    assert_eq!((landed.id, landed.name.as_str()), (TrackId(3), "Later"));
}
