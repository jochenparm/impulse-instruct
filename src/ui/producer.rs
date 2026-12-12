//! Push-to-talk capture and session spend for the window.

use crossbeam_channel::Receiver;
use egui::{Key, Ui};

use crate::agent;
use crate::audio::capture::{self, Capture};

#[derive(Default)]
pub(super) struct Talk {
    take: Option<Capture>,
    held: bool,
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
    /// Capture while held and hand the clip to the agent on release, as
    /// said in the project of `epoch`.
    pub(super) fn press(
        &mut self,
        ui: &mut Ui,
        agent: &agent::Handle,
        epoch: u64,
        button: egui::Button<'_>,
    ) -> (Option<f32>, Option<Heard>) {
        let (mut level, mut heard) = (None, None);
        let talk = ui.add(button);
        super::probe::identify(&talk, "ask.talk");
        let held = ui.is_enabled()
            && (talk.is_pointer_button_down_on() || ui.input(|i| i.key_down(Key::F9)));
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
            // Released: close it and hand over what was said.
            (false, Some(take)) => heard = Some(agent.hear(epoch, take.stop())),
            _ => {}
        }
        self.held = held;
        (level, heard)
    }

    pub(super) fn error(&self) -> &str {
        &self.error
    }
}
