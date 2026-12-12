use super::*;
use crate::{conductor, model::SceneId, ui::next::selection::Cell};
use std::time::Duration;

fn settle(h: &conductor::Handle) -> Arc<View> {
    assert!(
        h.undo_when_at(Some(u64::MAX))
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_none()
    );
    h.view()
}

#[test]
fn duplicate_uses_the_range_edges_preserves_phase_and_leaves_prior_copy_intact() {
    let (h, _ports, _worker) = conductor::spawn(source(), Box::new(|_| true));
    let before = h.view();
    let source = &before.session.project;
    let mut selected = EditSelection::default();
    let mut clipboard = Clipboard::default();
    selected.notes(TRACK, CLIP, 240, [1].into());
    assert!(clipboard.copy_at(source, &selected));
    let old = clipboard.payload.clone().unwrap();
    selected.time(vec![TRACK], 720, 2640);
    let initial = selected.clone();
    clipboard.duplicate_at(&h, before.epoch(), source, &selected);
    let after = settle(&h);
    assert!(!clipboard.finish_duplicate(source, &mut selected));
    assert_eq!(selected, initial);
    let p = &after.session.project;
    assert!(clipboard.finish_duplicate(p, &mut selected));
    assert!(matches!(
        selected.items,
        Items::Time {
            start: 2640,
            end: 4560,
            ..
        }
    ));
    assert!(Arc::ptr_eq(&old, clipboard.payload.as_ref().unwrap()));
    assert_eq!(after.history_cursor, before.history_cursor + 1);
    let track = p.track(TRACK).unwrap();
    let a = track.timeline[2];
    let b = track.timeline[3];
    assert_eq!((a.start, a.len, a.offset), (2640, 720, 360));
    assert_eq!((b.start, b.len, b.offset), (3840, 480, 0));
    assert_ne!(a.clip, CLIP);
    assert_eq!(a.clip, b.clip);
    let copy = p.clip(a.clip).unwrap().1;
    let original = source.clip(CLIP).unwrap().1;
    assert!(!Arc::ptr_eq(&copy.allocation, &original.allocation));
    assert_eq!(copy.notes, original.notes);
    assert_eq!(copy.automation, original.automation);
    assert!(
        h.undo()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_some()
    );
    assert_eq!(&h.view().session.project.tracks, &source.tracks);
}

#[test]
fn duplicate_checks_the_current_destination_and_preserves_a_later_selection() {
    let (h, _ports, _worker) = conductor::spawn(source(), Box::new(|_| true));
    let before = h.view();
    let p = &before.session.project;
    let parts = &p.track(TRACK).unwrap().timeline;
    let mut selection = EditSelection::default();
    selection.placement(TRACK, parts[0], false);
    assert!(
        !Clipboard::can_duplicate(p, &selection),
        "would overlap the second placement"
    );
    selection.placement(TRACK, parts[1], false);
    assert!(Clipboard::can_duplicate(p, &selection));
    let mut clipboard = Clipboard::default();
    clipboard.duplicate_at(&h, before.epoch(), p, &selection);
    selection.placement(TRACK, parts[0], false);
    let latest = selection.clone();
    let current = settle(&h);
    assert!(!clipboard.finish_duplicate(&current.session.project, &mut selection));
    assert_eq!(selection, latest);

    // Reuse a stale display after the copy filled the destination.
    selection.placement(TRACK, parts[1], false);
    clipboard.duplicate_at(&h, before.epoch(), p, &selection);
    let refused = settle(&h);
    assert!(!clipboard.finish_duplicate(&refused.session.project, &mut selection));
    assert!(clipboard.notice.is_some());
    assert_eq!(refused.history_cursor, current.history_cursor);
    assert_eq!(
        refused.session.project.tracks,
        current.session.project.tracks
    );
}

#[test]
fn duplicate_scene_cells_keep_relative_rows_and_repeated_material() {
    let s = source();
    let start = s.project.next_id;
    let mut cmds = (0..5)
        .map(|n| Command::AddScene {
            name: format!("Section {n}"),
        })
        .collect::<Vec<_>>();
    let cell = |i| Cell {
        track: TRACK,
        clip: CLIP,
        scene: Some(SceneId(start + i)),
    };
    for i in [0, 2, 3] {
        cmds.push(Command::SetSceneClip {
            scene: cell(i).scene.unwrap(),
            track: TRACK,
            clip: Some(CLIP),
        });
    }
    let (h, _ports, _worker) = conductor::spawn(apply(s, cmds), Box::new(|_| true));
    let before = h.view();
    let mut selected = EditSelection::default();
    selected.cells(vec![cell(2), cell(0)], false);
    let mut clipboard = Clipboard::default();
    clipboard.duplicate_at(&h, before.epoch(), &before.session.project, &selected);
    let view = settle(&h);
    let p = &view.session.project;
    assert!(clipboard.finish_duplicate(p, &mut selected));
    let Items::Clips(copies) = selected.items else {
        panic!("no copies selected")
    };
    assert_eq!(copies.len(), 2);
    assert_eq!(copies[0].scene, Some(p.scenes[6].id));
    assert_eq!(copies[1].scene, Some(p.scenes[4].id));
    assert!(copies.iter().all(|c| c.is_live(p)));
    assert_eq!(copies[0].clip, copies[1].clip);
    assert_ne!(copies[0].clip, CLIP);
    assert!(p.scenes[5].clips.is_empty());
    assert!(cell(3).is_live(p));
    assert_eq!(view.history_cursor, before.history_cursor + 1);
}

#[test]
fn the_copy_is_selected_after_an_unrelated_edit_but_not_after_recreation() {
    for replace in [false, true] {
        let (h, _ports, _worker) = conductor::spawn(source(), Box::new(|_| true));
        let before = h.view();
        let p = &before.session.project;
        let mut selected = EditSelection::default();
        selected.placement(TRACK, p.track(TRACK).unwrap().timeline[1], false);
        let source = selected.clone();
        let mut clipboard = Clipboard::default();
        clipboard.duplicate_at(&h, before.epoch(), p, &selected);
        let after = settle(&h);
        assert!(!clipboard.finish_duplicate(p, &mut selected));
        if replace {
            assert!(
                h.undo()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .is_some()
            );
            let mut other = Clipboard::default();
            let view = h.view();
            other.duplicate_at(&h, view.epoch(), &view.session.project, &selected);
        } else {
            h.submit(Transaction {
                author: Author::Api,
                at: At::Now,
                label: "Add track".into(),
                cmds: vec![Command::AddTrack {
                    name: "Another".into(),
                    role: None,
                }],
            })
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        }
        let current = settle(&h);
        let track = current.session.project.track(TRACK).unwrap();
        assert_eq!(
            track.timeline,
            after.session.project.track(TRACK).unwrap().timeline
        );
        assert_eq!(
            clipboard.finish_duplicate(&current.session.project, &mut selected),
            !replace
        );
        if replace {
            assert_eq!(selected, source);
        } else {
            let copy = *track.timeline.last().unwrap();
            assert_eq!(selected.items, Items::Placements(vec![(TRACK, copy)]));
        }
    }
}
