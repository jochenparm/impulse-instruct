use super::*;
use egui::{Context, Event, RawInput};

/// Feed the same physical mouse events, varying how they fall between frames.
fn click_frames(
    current: f32,
    draw: fn(&mut Ui, &mut f32) -> Response,
    clicks: &[&[bool]],
) -> Vec<f32> {
    click_targets(current, draw, clicks, |_| Owner::Master)
}

fn click_targets(
    mut current: f32,
    draw: fn(&mut Ui, &mut f32) -> Response,
    clicks: &[&[bool]],
    owner: impl Fn(usize) -> Owner,
) -> Vec<f32> {
    let ctx = Context::default();
    let mut edits = Edits::default();
    let mut pos = egui::Pos2::ZERO;
    let mut commits = vec![];
    for (frame, buttons) in std::iter::once(&[][..])
        .chain(clicks.iter().copied())
        .enumerate()
    {
        let events = std::iter::once(Event::PointerMoved(pos))
            .chain(buttons.iter().map(|pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: *pressed,
                modifiers: Default::default(),
            }))
            .collect();
        let mut output = ctx.run_ui(
            RawInput {
                time: Some(frame as f64 / 60.0),
                events,
                ..Default::default()
            },
            |ui| {
                if let Some(value) = edits.adjust(ui, current, owner(frame), |ui, value| {
                    let r = draw(ui, value);
                    if frame == 0 {
                        pos = r.rect.center();
                    }
                    r
                }) {
                    current = value;
                    commits.push(value);
                }
                if !ui.input(|i| i.pointer.primary_down()) {
                    edits.drag = None;
                }
            },
        );
        output.textures_delta.clear();
    }
    commits
}

#[test]
fn a_gain_press_cannot_transfer_to_a_replacement_strip() {
    let gain = |ui: &mut Ui, v: &mut f32| kit::fader(ui, "gain", "Gain", v);
    let old = Owner::Allocation(Arc::new(()));
    let new = Owner::Allocation(Arc::new(()));
    let replacement = |frame| if frame == 0 { old.clone() } else { new.clone() };
    for edges in [&[&[true, false][..]][..], &[&[true][..], &[false][..]]] {
        assert!(click_targets(0.5, gain, edges, replacement).is_empty());
    }
    let edits = click_targets(0.5, gain, &[&[], &[true], &[false]], replacement);
    assert_eq!(edits.len(), 1);
    assert_ne!(edits[0], 0.5);
}

#[test]
fn gain_click_commits_once_even_when_press_and_release_share_a_frame() {
    let gain = |ui: &mut Ui, v: &mut f32| kit::fader(ui, "gain", "Gain", v);
    let deliberate = click_frames(0.5, gain, &[&[true], &[false]]);
    assert_eq!(deliberate.len(), 1);
    assert_ne!(deliberate[0], 0.5);
    assert_eq!(click_frames(0.5, gain, &[&[true, false]]), deliberate);
}

#[test]
fn pan_double_click_resets_once_even_when_clicks_share_a_frame() {
    let pan = |ui: &mut Ui, v: &mut f32| pan_slider(ui, v, "test");
    for frames in [
        &[&[true, false, true, false][..]][..],
        &[&[true, false][..], &[true, false][..]],
    ] {
        assert_eq!(click_frames(0.6, pan, frames), vec![0.0]);
    }
}

#[test]
fn the_mixer_shows_pan_from_the_centre() {
    assert_eq!(pan_text(0.0), "C");
    assert_eq!(pan_text(-0.12), "L12");
    assert_eq!(pan_text(0.5), "R50");
}
