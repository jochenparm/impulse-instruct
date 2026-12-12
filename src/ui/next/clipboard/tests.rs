use super::*;
use crate::{
    command::{Session, apply_tx},
    model::{InsertId, Placement, StripRef},
};
use std::collections::BTreeSet;

const TRACK: TrackId = TrackId(0);
const CLIP: ClipId = ClipId(1);

fn apply(s: Session, cmds: Vec<Command>) -> Session {
    apply_tx(
        s,
        &Transaction {
            at: At::Now,
            author: Author::User,
            label: "Edit".into(),
            cmds,
        },
        0,
    )
    .unwrap()
    .session
}
fn source() -> Session {
    apply(
        Session::default(),
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::AddClip {
                track: TRACK,
                name: Some("Phrase".into()),
                bars: Some(1),
                launch: None,
                notes: Some(vec![
                    NoteSpec {
                        start: 240,
                        len: 200,
                        pitch: 52,
                        vel: Some(72),
                        prob: Some(0.5),
                        ratchet: Some(2),
                        cond: None,
                    },
                    NoteSpec {
                        start: 720,
                        len: 300,
                        pitch: 57,
                        vel: None,
                        prob: None,
                        ratchet: None,
                        cond: None,
                    },
                ]),
            },
            Command::AddInsert {
                strip: StripRef::Track { track: TRACK },
                plugin: "clap:delay".into(),
                at: None,
            },
            Command::SetAutomation {
                clip: CLIP,
                target: ParamTarget {
                    insert: Some(InsertId(2)),
                    id: 7,
                },
                points: vec![
                    AutoPoint {
                        tick: 120,
                        value: 0.25,
                    },
                    AutoPoint {
                        tick: 480,
                        value: 0.75,
                    },
                ],
            },
            Command::PlaceClip {
                clip: CLIP,
                start: 480,
                len: 960,
                offset: Some(120),
            },
            Command::PlaceClip {
                clip: CLIP,
                start: 1920,
                len: 480,
                offset: None,
            },
        ],
    )
}

#[test]
fn pasting_an_intersection_keeps_relative_silence_offsets_and_shared_material() {
    let source = source();
    let mut selected = EditSelection::default();
    selected.time(vec![TRACK], 720, 2160);
    let copied = Payload::copy(&source.project, &selected.items).unwrap();
    selected.timeline_cursor(TRACK, 3840);
    let cmds = copied.plan(&source.project, &selected).unwrap();
    let p = apply(source.clone(), cmds).project;
    let track = p.track(TRACK).unwrap();
    let pasted = &track.timeline[2..];
    let id = track.clips.last().unwrap().id;
    assert_ne!(id, CLIP);
    assert_eq!(
        pasted,
        [
            Placement {
                clip: id,
                start: 3840,
                len: 720,
                offset: 360
            },
            Placement {
                clip: id,
                start: 5040,
                len: 240,
                offset: 0
            }
        ]
    );
    assert_eq!(
        track.clips.last().unwrap().automation,
        source.project.clip(CLIP).unwrap().1.automation
    );

    // In a fresh track the insert is re-created and the lane follows its new numeric ID.
    selected.clear();
    let dest = apply(
        Session::default(),
        vec![
            Command::AddScene { name: "One".into() },
            Command::AddScene { name: "Two".into() },
        ],
    );
    let cmds = copied.plan(&dest.project, &selected).unwrap();
    let fresh = apply(dest, cmds).project;
    let added = &fresh.tracks[0];
    assert_ne!(added.inserts[0].id, InsertId(2));
    assert_eq!(
        added.clips[0].automation[0].target.insert,
        Some(added.inserts[0].id)
    );
}

#[test]
fn note_and_point_pastes_shift_material_preserve_neighbours_and_respect_locks() {
    let s = source();
    let mut selected = EditSelection::default();
    selected.notes(TRACK, CLIP, 1200, BTreeSet::from([1, 2]));
    let notes = Payload::copy(&s.project, &selected.items).unwrap();
    let copied = apply(s.clone(), notes.plan(&s.project, &selected).unwrap());
    let ns = &copied.project.clip(CLIP).unwrap().1.notes;
    assert_eq!(
        (
            ns[2].start,
            ns[2].pitch,
            ns[2].vel,
            ns[2].prob,
            ns[2].ratchet
        ),
        (1200, 52, 72, 0.5, 2)
    );
    assert_eq!(ns[3].start, 1680);
    let target = ParamTarget {
        insert: Some(InsertId(2)),
        id: 7,
    };
    selected.points(TRACK, CLIP, target, 960, BTreeSet::from([120, 480]));
    let points = Payload::copy(&s.project, &selected.items).unwrap();
    let p = apply(s.clone(), points.plan(&s.project, &selected).unwrap()).project;
    assert_eq!(
        p.clip(CLIP).unwrap().1.automation[0]
            .points
            .iter()
            .map(|p| (p.tick, p.value))
            .collect::<Vec<_>>(),
        [(120, 0.25), (480, 0.75), (960, 0.25), (1320, 0.75)]
    );
    for target in [LockTarget::Clip(CLIP), LockTarget::Track(TRACK)] {
        let locked = apply(s.clone(), vec![Command::Lock { target }]);
        assert!(points.plan(&locked.project, &selected).is_none());
        assert!(notes.plan(&locked.project, &selected).is_none());
    }
}

#[test]
fn paste_refuses_a_later_lock_and_another_project_even_with_reused_ids() {
    let source = source();
    let (handle, _ports, _worker) = crate::conductor::spawn(source.clone(), Box::new(|_| true));
    let before = handle.view();
    let mut selection = EditSelection::default();
    selection.notes(TRACK, CLIP, 1600, BTreeSet::from([1]));
    let p = &before.session.project;
    let cmds = Payload::copy(p, &selection.items)
        .unwrap()
        .plan(p, &selection)
        .unwrap();
    let timeout = std::time::Duration::from_secs(2);
    handle
        .submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: "Lock".into(),
            cmds: vec![Command::Lock {
                target: LockTarget::Clip(CLIP),
            }],
        })
        .recv_timeout(timeout)
        .unwrap()
        .unwrap();
    let result = submit_paste(&handle, before.epoch(), p, cmds.clone())
        .recv_timeout(timeout)
        .unwrap();
    assert!(result.is_err());
    assert_eq!(handle.view().undo.as_deref(), Some("Lock"));
    handle
        .open(source, vec![], Author::User, "Replace")
        .recv_timeout(timeout)
        .unwrap();
    let result = submit_paste(&handle, before.epoch(), p, cmds)
        .recv_timeout(timeout)
        .unwrap();
    assert!(result.is_err());
    assert_eq!(
        handle
            .view()
            .session
            .project
            .clip(CLIP)
            .unwrap()
            .1
            .notes
            .len(),
        2
    );
}
