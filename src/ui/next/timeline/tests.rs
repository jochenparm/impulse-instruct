use super::*;
use crate::model::{ClipId, Role};

#[test]
fn remove_during_a_drag_then_undo_cannot_revive_the_gesture() {
    let source = Placement {
        clip: ClipId(6),
        start: 0,
        len: 3840,
    };
    let mut track = Track::new(TrackId(1), "Bass".into(), Role::Bass);
    let removed = Project {
        tracks: vec![track.clone().into()],
        ..Project::default()
    };
    track.timeline.push(source);
    let restored = Project {
        tracks: vec![track.into()],
        ..Project::default()
    };
    let widget = egui::Id::unique("source");
    let ctx = egui::Context::default();
    let drag = Drag {
        track: TrackId(1),
        original: source,
        widget,
        edit: Edit::Move,
        origin: 120.0,
    };
    let mut timeline = Timeline {
        drag: Some(drag),
        ..Timeline::default()
    };

    let next_frame = |timeline: &mut Timeline| {
        ctx.run_ui(Default::default(), |_| {
            timeline.retain_drag(&restored, &ctx)
        })
        .textures_delta
        .clear();
    };

    ctx.set_dragged_id(widget);
    timeline.retain_drag(&restored, &ctx);
    assert!(timeline.drag.is_some());
    timeline.retain_drag(&removed, &ctx);
    assert!(timeline.drag.is_none(), "removed while still held");
    ctx.stop_dragging();
    timeline.retain_drag(&removed, &ctx);
    next_frame(&mut timeline);
    assert!(timeline.drag.is_none(), "undo after release");

    timeline.drag = Some(drag);
    ctx.set_dragged_id(widget);
    ctx.stop_dragging();
    timeline.retain_drag(&restored, &ctx);
    assert!(
        timeline.drag.is_some(),
        "a normal release can commit its final position"
    );
    next_frame(&mut timeline);
    assert!(
        timeline.drag.is_none(),
        "a release outside the visible lane is discarded"
    );
}

#[test]
fn moving_and_resizing_refuse_a_replaced_placement_without_an_undo_step() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let submit = |cmds| {
        handle
            .submit(Transaction {
                author: Author::Api,
                label: "External edit".into(),
                at: At::Now,
                cmds: serde_json::from_value(cmds).unwrap(),
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap()
    };
    submit(json!([
        {"cmd":"add_track","name":"Bass"},
        {"cmd":"add_clip","track":0,"name":"First"},
        {"cmd":"add_clip","track":0,"name":"Second"},
        {"cmd":"place_clip","clip":1,"start":0,"len":960}
    ]));
    let track = TrackId(0);
    let mut timeline = Timeline::default();
    for edit in [Edit::Move, Edit::Resize] {
        let observed = handle.view().session.project.tracks[0].timeline[0];
        let replacement = match edit {
            Edit::Move => Placement {
                clip: ClipId(2),
                ..observed
            },
            Edit::Resize => Placement {
                len: observed.len * 2,
                ..observed
            },
        };
        // The API still supports removing whatever occupies this address.
        submit(json!([
            {"cmd":"remove_placement","track":track,"start":observed.start},
            {"cmd":"place_clip","clip":replacement.clip,"start":replacement.start,"len":replacement.len}
        ]));
        let before = handle.view();
        assert_eq!(before.session.project.tracks[0].timeline, [replacement]);

        timeline.edit(&handle, track, observed, edit.apply(observed, 960.0, 960));
        let refusal = timeline
            .changes
            .pop()
            .unwrap()
            .recv_timeout(wait)
            .unwrap()
            .unwrap_err();
        assert!(refusal.to_string().contains("changed"), "{refusal}");
        let after = handle.view();
        assert_eq!(after.session, before.session);
        assert_eq!(after.history, before.history);
        assert_eq!(after.history_cursor, before.history_cursor);

        let new = edit.apply(replacement, 960.0, 960);
        timeline.edit(&handle, track, replacement, new);
        timeline
            .changes
            .pop()
            .unwrap()
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
        let landed = handle.view();
        assert_eq!(landed.session.project.tracks[0].timeline, [new]);
        assert_eq!(landed.history_cursor, before.history_cursor + 1);
    }
}
