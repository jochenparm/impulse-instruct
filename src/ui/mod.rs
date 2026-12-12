//! The application window and its editing, routing, and project controls.

pub(crate) mod automation;
mod bounce;
pub mod devices;
pub(crate) mod instrument;
mod meters;
mod midi_file;
mod midi_panel;
pub mod mixer_routing;
mod modulators;
pub mod monitor;
pub mod next;
pub(crate) mod piano_roll;
pub mod probe;
pub mod producer;
mod projects;
pub mod routing;
pub(crate) mod step_grid;

use std::time::Duration;

/// How often the window looks for new console lines while idle.
const CONSOLE_POLL: Duration = Duration::from_millis(250);
/// How often the position display updates while playing.
const PLAYING_FRAME: Duration = Duration::from_millis(33);

/// Input queued while the old song was on screen belongs to that song,
/// including auto-repeat and pointer drags until the controls are released.
fn discard_previous_input(ui: &mut egui::Ui, changed: bool, held: &mut bool) {
    if changed || *held {
        *held = ui.input_mut(|input| {
            input.events.clear();
            !input.keys_down.is_empty() || input.pointer.any_down()
        });
        if *held {
            ui.disable();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_queued_save_and_its_repeats_end_with_the_displayed_song() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let ctx = Context::default();
        let mut held = false;
        let mut frame = |changed, presses: &[bool], saves| {
            let events = presses
                .iter()
                .map(|pressed| Event::Key {
                    key: Key::S,
                    physical_key: None,
                    pressed: *pressed,
                    repeat: false,
                    modifiers: Modifiers::COMMAND,
                })
                .collect();
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    super::discard_previous_input(ui, changed, &mut held);
                    assert_eq!(
                        ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::S)),
                        saves
                    );
                },
            );
            output.textures_delta.clear();
        };
        frame(true, &[true, false], false);
        frame(false, &[true, false], true);
        frame(true, &[true], false);
        frame(false, &[true], false);
        frame(false, &[false], false);
        frame(false, &[true, false], true);
    }
}
