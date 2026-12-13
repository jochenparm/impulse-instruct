use super::*;
use egui::{
    Context, Event,
    PointerButton::{Primary, Secondary},
    RawInput,
};

#[derive(Clone, Copy, Debug)]
enum Control {
    Gain,
    Pan,
    Send,
}
use Control::*;

#[derive(Clone, Copy)]
enum Input {
    Down,
    Move,
    Up,
    MovedUp,
    OtherDown,
    OtherUp,
}
use Input::*;

/// Play the same pointer edges with different paint boundaries. Frame zero
/// displays the original strip, and the final empty frames drain deferred input.
fn gestures(
    control: Control,
    button: PointerButton,
    frames: &[&[Input]],
    target: impl Fn(usize) -> (u64, usize),
) -> Vec<f32> {
    let ctx = Context::default();
    let mut edits = Edits::default();
    let mut pos = egui::Pos2::ZERO;
    let owners = [Arc::new(()), Arc::new(())];
    let mut current = 0.6;
    let mut commits = vec![];
    for (frame, events) in std::iter::once(&[][..])
        .chain(frames.iter().copied())
        .chain([&[][..], &[][..]])
        .enumerate()
    {
        let (epoch, strip) = target(frame);
        if edits.epoch != epoch {
            edits.drag = None;
            edits.epoch = epoch;
        }
        let mut input = RawInput {
            time: Some(frame as f64 / 60.0),
            ..Default::default()
        };
        for edge in events {
            if matches!(edge, Move | MovedUp) {
                pos += if matches!(control, Pan) {
                    vec2(23.0, 0.0)
                } else {
                    vec2(0.0, -23.0)
                };
            }
            match edge {
                Move => {
                    input.events.push(Event::PointerMoved(pos));
                }
                Down | Up | MovedUp | OtherDown | OtherUp => {
                    if matches!(edge, Down) {
                        input.events.push(Event::PointerMoved(pos));
                    }
                    let button = match edge {
                        OtherDown | OtherUp if button == Primary => Secondary,
                        OtherDown | OtherUp => Primary,
                        _ => button,
                    };
                    input.events.push(Event::PointerButton {
                        pos,
                        button,
                        pressed: matches!(edge, Down | OtherDown),
                        modifiers: Default::default(),
                    });
                }
            }
        }
        let mut output = ctx.run_ui(input, |ui| {
            let owner = Owner::Allocation(owners[strip].clone());
            if let Some(value) = edits.adjust(ui, current, owner, None, 1., |ui, value| {
                let r = match control {
                    Gain => kit::fader(ui, "gain", "Gain", value),
                    Pan => pan_slider(ui, value, "pan"),
                    Send => kit::parameter_knob(
                        ui,
                        "send",
                        "Send",
                        value,
                        t::TEXT,
                        kit::KnobFace {
                            compact: true,
                            ..Default::default()
                        },
                    ),
                };
                if frame == 0 {
                    pos = r.rect.center();
                }
                r
            }) {
                current = value;
                commits.push(value);
            }
            if !ui.input(|i| i.pointer.button_down(button)) {
                edits.drag = None;
            }
        });
        output.textures_delta.clear();
    }
    commits
}

fn same(_: usize) -> (u64, usize) {
    (1, 0)
}
fn replaced(frame: usize) -> (u64, usize) {
    (1, usize::from(frame > 0))
}

#[test]
fn a_gain_press_cannot_transfer_to_a_replacement_strip() {
    assert!(gestures(Gain, Primary, &[&[Down, Up]], replaced).is_empty());
    assert!(gestures(Gain, Primary, &[&[Down], &[Up]], replaced).is_empty());
    let edits = gestures(Gain, Primary, &[&[], &[Down], &[Up]], replaced);
    assert_eq!(edits.len(), 1);
    assert_ne!(edits[0], 0.6);
}

#[test]
fn gain_click_commits_once_even_when_press_and_release_share_a_frame() {
    let deliberate = gestures(Gain, Primary, &[&[Down], &[Up]], same);
    assert_eq!(deliberate.len(), 1);
    assert_ne!(deliberate[0], 0.6);
    assert_eq!(gestures(Gain, Primary, &[&[Down, Up]], same), deliberate);
}

#[test]
fn pan_double_click_resets_once_even_when_clicks_share_a_frame() {
    assert_eq!(
        gestures(Pan, Primary, &[&[Down, Up, Down, Up]], same),
        [0.0]
    );
    assert_eq!(
        gestures(Pan, Primary, &[&[Down, Up], &[Down, Up]], same),
        [0.0]
    );
}

#[test]
fn both_clicks_to_center_pan_must_belong_to_the_same_strip_and_project() {
    let clicks: &[&[Input]] = &[&[Down, Up], &[], &[Down, Up]];
    assert!(gestures(Pan, Primary, clicks, replaced).is_empty());
    assert!(gestures(Pan, Primary, clicks, |f| (1, usize::from(f >= 2))).is_empty());
    assert!(gestures(Pan, Primary, clicks, |f| (1 + u64::from(f >= 2), 0)).is_empty());
}

#[test]
fn drag_commits_once_to_the_pressed_strip_even_in_one_frame() {
    for control in [Gain, Pan, Send] {
        let split: &[&[Input]] = &[&[Down], &[Move], &[Up]];
        let fast: &[&[Input]] = &[&[Down, Move, Up]];
        let release_only: &[&[Input]] = &[&[Down, MovedUp]];
        let expected = gestures(control, Primary, split, same);
        assert_eq!(expected.len(), 1, "{control:?}");
        assert_ne!(expected[0], 0.6);
        for button in [Primary, Secondary] {
            for events in [split, fast, release_only] {
                assert!(gestures(control, button, events, replaced).is_empty());
                assert_eq!(
                    gestures(control, button, events, same),
                    expected,
                    "{control:?} {button:?}"
                );
            }
        }
    }
}

#[test]
fn tapping_the_other_button_keeps_the_original_strip_drag() {
    let plain: &[&[Input]] = &[&[Down], &[Move], &[Move], &[Up]];
    let tap_first: &[&[Input]] = &[&[Down, OtherDown, OtherUp], &[Move], &[MovedUp]];
    let tap_midway: &[&[Input]] = &[&[Down], &[Move], &[OtherDown], &[OtherUp], &[MovedUp]];
    let together: &[&[Input]] = &[&[Down, Move, OtherDown, OtherUp, MovedUp]];
    for control in [Gain, Pan, Send] {
        for button in [Primary, Secondary] {
            let expected = gestures(control, button, plain, same);
            assert_eq!(expected.len(), 1);
            for frames in [tap_first, tap_midway, together] {
                assert_eq!(
                    gestures(control, button, frames, same),
                    expected,
                    "{control:?} {button:?}"
                );
                assert!(gestures(control, button, frames, |f| (1, usize::from(f > 1))).is_empty());
            }
        }
    }
}

#[test]
fn the_mixer_shows_pan_from_the_centre() {
    assert_eq!(pan_text(0.0), "C");
    assert_eq!(pan_text(-0.12), "L12");
    assert_eq!(pan_text(0.5), "R50");
}
