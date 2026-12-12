//! Push-to-talk capture and session spend for the window.

use crossbeam_channel::Receiver;
use egui::{Key, Ui};

use crate::agent;
use crate::audio::capture::{self, Capture, Recording};

#[derive(Default)]
pub(super) struct Talk {
    take: Option<Capture>,
    held: bool,
    key_held: bool,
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

impl Talk {
    /// Capture while held and give the clip back on release.
    pub(super) fn press(
        &mut self,
        ui: &mut Ui,
        button: egui::Button<'_>,
    ) -> (Option<f32>, Option<Recording>) {
        let (mut level, mut clip) = (None, None);
        let talk = ui.add(button);
        super::probe::identify(&talk, "ask.talk");
        // A modal owns any F9 press started behind it until that press is released.
        let key_allowed = ui.memory(|m| m.is_above_modal_layer(talk.layer_id));
        self.key_held = ui.is_enabled()
            && ui.input(|input| {
                let press = input.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key {
                            key: Key::F9,
                            pressed: true,
                            repeat: false,
                            ..
                        }
                    )
                });
                input.key_down(Key::F9) && if press { key_allowed } else { self.key_held }
            });
        let held = ui.is_enabled() && (talk.is_pointer_button_down_on() || self.key_held);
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
