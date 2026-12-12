use super::*;
use egui::{
    Context, Event, Modifiers, PointerButton, RawInput,
    accesskit::{ActionRequest, TreeId},
};

#[test]
fn channel_colours_follow_the_signal_in_dbfs() {
    let ctx = Context::default();
    font::install(&ctx);
    for (db, hot, clipped) in [
        (-12.0, false, false),
        (-1.0, true, false),
        (0.0, true, false),
        (1.0, true, true),
    ] {
        let level = crate::audio::db_to_lin(db);
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            channel_level(
                ui,
                "strip",
                "Master",
                &mut 0.5,
                tokens::TEXT,
                Some(([level; 2], [0.0; 2])),
            );
        });
        output.textures_delta.clear();
        let lit = |color| {
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == color))
        };
        assert_eq!(lit(tokens::METER_CLIP), clipped, "clip band at {db} dBFS");
        assert_eq!(lit(tokens::METER_HOT), hot, "warning band at {db} dBFS");
    }
}

#[test]
fn gain_scale_and_the_real_slider_cover_silence_unity_and_headroom() {
    for db in [-48.0, -24.0, -12.0, 0.0] {
        let gain = crate::audio::db_to_lin(db);
        assert!((gain_at(position(gain)) - gain).abs() < 0.00001);
    }
    assert_eq!(gain_at(0.0), 0.0);
    assert!((gain_at(1.0) - MAX_GAIN).abs() < 0.00001);

    let ctx = Context::default();
    font::install(&ctx);
    ctx.enable_accesskit();
    let mut gain = 0.5;
    let mut frame = |events: Vec<Event>| {
        let mut response = None;
        let mut output = ctx.run_ui(
            RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                response = Some(channel_level(
                    ui,
                    "test",
                    "Lead",
                    &mut gain,
                    tokens::TEXT,
                    Some(([1.0, 0.5], [1.0, 0.75])),
                ));
            },
        );
        output.textures_delta.clear();
        (
            response.unwrap(),
            gain,
            output.platform_output.accesskit_update.take().unwrap(),
        )
    };
    let (fader, _, tree) = frame(vec![]);
    let get = |id: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(id))
            .unwrap()
    };
    let node = get("test.gain");
    assert_eq!(node.1.role(), Role::Slider);
    assert_eq!(node.1.numeric_value(), Some(0.5));
    assert_eq!(
        get("test.level").1.value(),
        Some("L 0.0 dBFS, held 0.0 dBFS · R -6.0 dBFS, held -2.5 dBFS")
    );
    for id in ["test.level.L", "test.level.R"] {
        assert_eq!(get(id).1.role(), Role::Meter);
    }
    assert_eq!(get("test.gain.db").1.value(), Some("0.0 dB"));
    let rail = travel(fader.rect);
    let bottom = pos2(rail.center().x, rail.bottom());
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let (start, value, _) = frame(vec![Event::PointerMoved(bottom), button(bottom, true)]);
    assert!(start.is_pointer_button_down_on() && start.changed());
    assert_eq!(value, 0.0);
    let outside = pos2(fader.rect.right() + fader.rect.width(), rail.top());
    let (drag, value, _) = frame(vec![Event::PointerMoved(outside)]);
    assert!(drag.dragged_by(PointerButton::Primary) && drag.changed());
    assert!((value - 1.0).abs() < f32::EPSILON);
    let (end, value, _) = frame(vec![button(outside, false)]);
    assert!(end.drag_stopped_by(PointerButton::Primary));
    assert!((value - 1.0).abs() < f32::EPSILON);

    let (click, value, _) = frame(vec![
        Event::PointerMoved(bottom),
        button(bottom, true),
        button(bottom, false),
    ]);
    assert!(click.clicked_by(PointerButton::Primary) && click.changed());
    assert_eq!(value, 0.0);
    click.request_focus();
    frame(vec![]);
    let (key, value, _) = frame(vec![Event::Key {
        key: Key::ArrowUp,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    assert!(key.has_focus() && key.changed());
    assert_eq!(value, VALUE_STEP);
    let (_, value, _) = frame(vec![Event::AccessKitActionRequest(ActionRequest {
        action: Action::SetValue,
        target_tree: TreeId::ROOT,
        target_node: node.0,
        data: Some(ActionData::NumericValue(0.8)),
    })]);
    assert!((value - 0.8).abs() < f32::EPSILON);
}
