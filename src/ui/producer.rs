//! Push-to-talk capture and session spend for the window.

use crossbeam_channel::Receiver;
use egui::{PointerButton, Response, Ui};

#[cfg(test)]
mod tests;

use super::next::kit::shortcuts::TALK;

use crate::agent;
use crate::audio::capture::{self, Capture, Recording};

#[derive(Default)]
pub(super) struct Talk {
    take: Option<Capture>,
    held: bool,
    key_held: bool,
    pointer_button: Option<PointerButton>,
    pub(super) error: String,
}

/// Whether a clip handed over became a request (and which), else why not.
pub(super) type Heard = Receiver<Result<agent::Asked, String>>;

/// What the session has spent, and its limit if it has one.
pub fn spend_line(spent_usd: f64, budget_usd: f64) -> String {
    if budget_usd > 0.0 {
        format!("${spent_usd:.3} of ${budget_usd:.2}")
    } else {
        format!("${spent_usd:.3}")
    }
}

/// The modifiers on the initial press decide who owns F9 until release.
fn talk_key_held(input: &egui::InputState, was_held: bool, key_allowed: bool) -> bool {
    let shortcut = TALK.key;
    input.key_down(shortcut.logical_key)
        && input
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                egui::Event::Key {
                    key,
                    modifiers,
                    pressed: true,
                    repeat: false,
                    ..
                } if *key == shortcut.logical_key => {
                    Some(key_allowed && modifiers.matches_exact(shortcut.modifiers))
                }
                _ => None,
            })
            .unwrap_or(was_held)
}

/// Track the original press through unrelated clicks and batched releases.
fn talk_pointer_button(
    talk: &Response,
    owner: Option<PointerButton>,
) -> (Option<PointerButton>, bool) {
    let rect = talk
        .ctx
        .layer_transform_to_global(talk.layer_id)
        .unwrap_or_default()
        * talk.interact_rect;
    talk.ctx.input(|input| {
        let released = owner.is_some_and(|button| input.pointer.button_released(button));
        if !talk.enabled() || !input.focused {
            return (None, released);
        }
        let mut held = owner;
        for event in &input.events {
            match event {
                egui::Event::WindowFocused(false) => held = None,
                egui::Event::PointerButton {
                    button,
                    pressed: false,
                    ..
                } if held == Some(*button) => held = None,
                egui::Event::PointerButton {
                    button,
                    pressed: true,
                    pos,
                    ..
                } if held.is_none() && talk.is_pointer_button_down_on() && rect.contains(*pos) => {
                    held = Some(*button);
                }
                _ => {}
            }
        }
        (
            held.filter(|button| input.pointer.button_down(*button)),
            released,
        )
    })
}

impl Talk {
    /// A hidden viewport can skip painting and deliver its events together on restore.
    /// Drop the open stream and its samples if the release may have gone to another window.
    pub(super) fn observe_window(&mut self, input: &egui::RawInput) {
        if !input.focused
            || input.viewport().minimized == Some(true)
            || input.events.contains(&egui::Event::WindowFocused(false))
        {
            self.take = None;
            self.held = false;
            self.key_held = false;
            self.pointer_button = None;
        }
    }

    /// Capture while held and give the clip back on release.
    pub(super) fn press(
        &mut self,
        ui: &mut Ui,
        button: egui::Button<'_>,
    ) -> (Option<f32>, Option<Recording>) {
        let (mut level, mut clip) = (None, None);
        // Keep ownership of the press after egui's click timeout.
        let talk = ui.add(button.sense(egui::Sense::click_and_drag()));
        super::probe::identify(&talk, "ask.talk");
        let key_allowed = ui.memory(|m| m.is_above_modal_layer(talk.layer_id));
        self.key_held = ui.is_enabled()
            && ui.input(|i| i.focused && talk_key_held(i, self.key_held, key_allowed));
        let (button, released) = talk_pointer_button(&talk, self.pointer_button);
        if released && !self.key_held {
            clip = self.take.take().map(|take| take.stop());
            self.held = false;
        }
        self.pointer_button = button;
        let held = self.pointer_button.is_some() || self.key_held;
        match (held, self.take.take()) {
            // Pressed: open the microphone, once.
            (true, None) if !self.held => match capture::start(None) {
                Ok(take) => {
                    self.take = Some(take);
                    self.error.clear();
                }
                Err(why) => self.error = format!("No microphone: {why}"),
            },
            (true, Some(take)) => {
                level = Some(take.level());
                self.take = Some(take);
            }
            // Released: close it; what was said is the caller's.
            (false, Some(take)) => clip = Some(take.stop()),
            _ => {}
        }
        self.held = held;
        (level, clip)
    }

    pub(super) fn error(&self) -> &str {
        &self.error
    }
}

#[test]
fn the_initial_f9_press_owns_talk_until_release() {
    use egui::{Context, Event, Key, Modifiers, RawInput};

    let f9 = |pressed, modifiers| Event::Key {
        key: Key::F9,
        physical_key: Some(Key::F9),
        pressed,
        repeat: false,
        modifiers,
    };
    for (at_press, during_hold, talks) in [
        (Modifiers::SHIFT, Modifiers::NONE, false),
        (Modifiers::NONE, Modifiers::SHIFT, true),
    ] {
        let ctx = Context::default();
        let mut held = false;
        let mut frame = |events| {
            ctx.begin_pass(RawInput {
                events,
                ..Default::default()
            });
            let down = ctx.input(|i| i.key_down(Key::F9));
            held = ctx.input(|i| talk_key_held(i, held, true));
            ctx.end_pass().textures_delta.clear();
            (down, held)
        };
        let press = vec![Event::ModifiersChanged(at_press), f9(true, at_press)];
        assert_eq!(frame(press), (true, talks), "F9 press");
        let change_shift = vec![Event::ModifiersChanged(during_hold)];
        assert_eq!(frame(change_shift), (true, talks), "only Shift changed");
        assert_eq!(
            frame(vec![f9(false, during_hold)]),
            (false, false),
            "F9 release"
        );
    }
}
