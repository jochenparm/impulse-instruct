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
