//! Push-to-talk capture and session spend for the window.

use crossbeam_channel::Receiver;
use egui::{PointerButton, Response, Ui};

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

/// A different button's release can end egui's drag while the original press is still down.
fn talk_pointer_button(talk: &Response, owner: Option<PointerButton>) -> Option<PointerButton> {
    if !talk.enabled() {
        return None;
    }
    if let Some(owner) = owner {
        return talk
            .ctx
            .input(|i| i.pointer.button_down(owner))
            .then_some(owner);
    }
    if !talk.is_pointer_button_down_on() {
        return None;
    }
    let rect = talk
        .ctx
        .layer_transform_to_global(talk.layer_id)
        .unwrap_or_default()
        * talk.interact_rect;
    talk.ctx.input(|i| {
        i.events.iter().find_map(|event| match event {
            egui::Event::PointerButton {
                pos,
                button,
                pressed: true,
                ..
            } if rect.contains(*pos) && i.pointer.button_down(*button) => Some(*button),
            _ => None,
        })
    })
}

impl Talk {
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
        self.key_held =
            ui.is_enabled() && ui.input(|i| talk_key_held(i, self.key_held, key_allowed));
        self.pointer_button = talk_pointer_button(&talk, self.pointer_button);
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
