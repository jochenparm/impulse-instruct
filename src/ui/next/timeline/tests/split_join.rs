mod gestures;
use super::*;
use crate::{command::Session, conductor, ui::next::kit::shortcuts::Action};
use serde_json::json;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);

// This guarded Undo cannot edit the project. Its reply follows the queued window edit.
fn settled(handle: &Handle) -> Arc<View> {
    assert!(
        handle
            .undo_when_at(Some(u64::MAX))
            .recv_timeout(WAIT)
            .unwrap()
            .is_none()
    );
    handle.view()
}

#[test]
fn the_two_edges_of_a_range_split_every_selected_track_as_one_edit() {
    let (h, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    external_edit(
        &h,
        json!([
            {"cmd":"add_track","name":"One"},
            {"cmd":"add_clip","track":0,"name":"Loop"},
            {"cmd":"place_clip","clip":1,"start":0,"len":3840,"offset":120},
            {"cmd":"add_track","name":"Two"},
            {"cmd":"add_clip","track":2,"name":"Loop"},
            {"cmd":"place_clip","clip":3,"start":0,"len":3840,"offset":240},
            {"cmd":"add_track","name":"Three"},
            {"cmd":"add_clip","track":4,"name":"Loop"},
            {"cmd":"place_clip","clip":5,"start":0,"len":3840}
        ]),
    );
    let before = h.view();
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    selection.time(vec![TrackId(0), TrackId(2)], 2880, 960);
    let initial = selection.clone();
    let plan = timeline
        .plan(Action::Split, &before.session.project, &selection, 240)
        .unwrap();
    timeline.arrange(&h, before.epoch(), &selection, plan);
    let after = settled(&h);
    timeline.refresh_selection(&after, 0.0, &mut selection, &mut WindowState::default());
    assert_eq!(initial, selection);
    assert_eq!(after.history_cursor, before.history_cursor + 1);
    let tracks = &after.session.project.tracks;
    for (t, offset) in [(&tracks[0], 120), (&tracks[1], 240)] {
        let spans: Vec<_> = t
            .timeline
            .iter()
            .map(|p| (p.start, p.len, p.offset))
            .collect();
        assert_eq!(
            spans,
            [
                (0, 960, offset),
                (960, 1920, offset + 960),
                (2880, 960, offset + 2880)
            ]
        );
    }
    assert_eq!(tracks[2], before.session.project.tracks[2]);
    assert!(
        timeline
            .plan(Action::Split, &after.session.project, &selection, 0)
            .is_none()
    );
    assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
    assert_eq!(
        h.view().session.project.tracks,
        before.session.project.tracks
    );
}

#[test]
fn join_never_includes_a_skipped_placement_or_a_reused_clip_number() {
    let (h, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    external_edit(&h, json!([{"cmd":"add_track","name":"One"}]));
    let clips = json!([
        {"cmd":"add_clip","track":0,"name":"Loop"},
        {"cmd":"place_clip","clip":1,"start":0,"len":480},
        {"cmd":"place_clip","clip":1,"start":960,"len":480},
        {"cmd":"place_clip","clip":1,"start":1920,"len":480}
    ]);
    external_edit(&h, clips.clone());
    let before = h.view();
    let t = &before.session.project.tracks[0];
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    selection.placement(t.id, t.timeline[2], false);
    selection.placement(t.id, t.timeline[0], true);
    assert!(
        timeline
            .plan(Action::Join, &before.session.project, &selection, 0)
            .is_none()
    );
    selection.placement(t.id, t.timeline[1], true);
    let plan = timeline
        .plan(Action::Join, &before.session.project, &selection, 0)
        .unwrap();
    assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
    external_edit(&h, clips);
    let replacement = h.view();
    assert_eq!(t, &replacement.session.project.tracks[0]);
    timeline.arrange(&h, before.epoch(), &selection, plan);
    let after = settled(&h);
    timeline.refresh_selection(&after, 0.0, &mut selection, &mut WindowState::default());
    assert!(timeline.message.contains("changed"), "{}", timeline.message);
    assert_eq!(after.session, replacement.session);
    assert_eq!(after.history, replacement.history);
}

#[test]
fn a_split_reply_waits_for_its_frame_and_leaves_a_later_choice_alone() {
    for other in [false, true] {
        let (h, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        external_edit(
            &h,
            json!([
                {"cmd":"add_track","name":"One"},
                {"cmd":"add_clip","track":0,"name":"Loop"},
                {"cmd":"place_clip","clip":1,"start":0,"len":1920},
                {"cmd":"place_clip","clip":1,"start":3840,"len":1920}
            ]),
        );
        let before = h.view();
        let t = &before.session.project.tracks[0];
        let mut timeline = Timeline::default();
        let mut selection = EditSelection::default();
        selection.placement(t.id, t.timeline[0], false);
        let plan = timeline
            .plan(Action::Split, &before.session.project, &selection, 960)
            .unwrap();
        timeline.arrange(&h, before.epoch(), &selection, plan);
        let after = settled(&h);
        let mut window = WindowState::default();
        let initial = selection.clone();
        timeline.refresh_selection(&before, 0.0, &mut selection, &mut window);
        assert_eq!(selection, initial);
        if other {
            selection.placement(t.id, t.timeline[1], false);
        } else {
            selection.choose_insertion(&before.session.project, 7680);
        }
        let cursor = selection.cursor;
        timeline.refresh_selection(&after, 0.0, &mut selection, &mut window);
        assert_eq!(selection.cursor, cursor);
        let row = &after.session.project.tracks[0].timeline;
        assert_eq!(row[1].start, 960);
        let expected = if other { &row[2..] } else { &row[..2] };
        assert_eq!(
            selection.items,
            Items::Placements(expected.iter().map(|p| (t.id, *p)).collect())
        );
    }
}
