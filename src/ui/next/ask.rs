//! The shared text and speech entry in the frame.
use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::ui::{probe, producer::Talk};
use egui::{Key, Modifiers, Ui};

use super::Workspace;

#[derive(Default)]
pub(super) struct Ask {
    text: String,
    talk: Talk,
    error: String,
}

impl Ask {
    pub(super) fn show(&mut self, ui: &mut Ui, space: &Workspace) {
        let id = egui::Id::unique("ask.input");
        if ui.is_enabled() && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let focused = ui.memory(|m| m.has_focus(id));
        let submit = ui.is_enabled() && focused && ui.input(|i| i.key_pressed(Key::Enter));
        let ask = ui.input(|i| i.modifiers.shift);
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.text)
                .id(id)
                .hint_text("Ask or do")
                .desired_width(super::tokens::ASK_WIDTH.min(ui.available_width())),
        );
        probe::identify(&field, "ask.input");
        if focused && ui.input(|i| i.key_pressed(Key::Escape)) {
            field.surrender_focus();
        }
        if submit && !self.text.trim().is_empty() {
            let text = self.text.trim();
            match command(text, ask) {
                Ok(command) => {
                    if let Some(cmd) = command {
                        space.handle.user(text, cmd);
                    } else {
                        space.agent.prompt(text);
                    }
                    self.text.clear();
                    self.error.clear();
                }
                Err(why) => self.error = why,
            }
        }
        let level = self.talk.button(ui, &space.agent);
        if level.is_some() {
            ui.label("Listening");
        } else if !self.talk.error().is_empty() {
            ui.label(self.talk.error());
        }
        if !self.error.is_empty() {
            ui.label(&self.error);
        }
    }
}

/// A slash explicitly requests a command. A sentence such as "play some jazz"
/// goes to the Producer even though its first word is also a command name.
fn command(text: &str, always_ask: bool) -> Result<Option<crate::command::Command>, String> {
    if always_ask {
        return Ok(None);
    }
    let explicit = text.strip_prefix('/');
    let body = explicit.unwrap_or(text).trim();
    let (name, args) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    let args = args.trim();
    if explicit.is_none()
        && (!COMMAND_TOOLS.contains_key(name) || (!args.is_empty() && !args.starts_with('{')))
    {
        return Ok(None);
    }
    let args = if args.is_empty() {
        Default::default()
    } else {
        serde_json::from_str(args)
            .map_err(|why| format!("Expected command arguments as JSON: {why}"))?
    };
    from_named(name, args).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Command;

    #[test]
    fn distinguishes_commands_from_conversation() {
        assert_eq!(command("play", false), Ok(Some(Command::Play)));
        assert_eq!(
            command("/set_tempo {\"bpm\":95}", false),
            Ok(Some(Command::SetTempo { bpm: 95.0 }))
        );
        assert_eq!(command("play some jazz", false), Ok(None));
        assert_eq!(command("/stop", true), Ok(None));
        assert!(command("/play some jazz", false).is_err());
        assert!(command("/missing", false).is_err());
    }
}
