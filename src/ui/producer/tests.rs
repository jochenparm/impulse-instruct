use super::*;
use egui::{Context, Event, Modifiers, PointerButton::Primary, RawInput, Rect};

#[test]
fn releasing_talk_then_pressing_elsewhere_ends_the_original_hold() {
    let ctx = Context::default();
    let mut held = None;
    let mut frame = |events| {
        let mut talk_rect = Rect::NOTHING;
        let mut other_rect = Rect::NOTHING;
        let mut ended = false;
        let mut output = ctx.run_ui(
            RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                let talk = ui.add(egui::Button::new("Talk").sense(egui::Sense::click_and_drag()));
                other_rect = ui.button("Other").rect;
                talk_rect = talk.rect;
                (held, ended) = talk_pointer_button(&talk, held);
            },
        );
        output.textures_delta.clear();
        (talk_rect.center(), other_rect.center(), held, ended)
    };
    let (talk, other, _, _) = frame(vec![]);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let (_, _, held, _) = frame(vec![Event::PointerMoved(talk), button(talk, true)]);
    assert_eq!(held, Some(Primary));
    let (_, _, held, ended) = frame(vec![
        button(talk, false),
        Event::PointerMoved(other),
        button(other, true),
    ]);
    assert!(ended);
    assert_eq!(held, None);
}

#[test]
fn losing_focus_or_minimizing_requires_a_new_talk_press() {
    let blurred = RawInput {
        focused: false,
        ..Default::default()
    };
    let restored = RawInput {
        events: vec![Event::WindowFocused(false), Event::WindowFocused(true)],
        ..Default::default()
    };
    let mut minimized = RawInput::default();
    minimized
        .viewports
        .get_mut(&minimized.viewport_id)
        .unwrap()
        .minimized = Some(true);
    for input in [blurred, restored, minimized] {
        let mut talk = Talk {
            held: true,
            key_held: true,
            pointer_button: Some(Primary),
            ..Default::default()
        };
        talk.observe_window(&input);
        assert!(!talk.held);
        assert!(!talk.key_held);
        assert_eq!(talk.pointer_button, None);
    }
}
