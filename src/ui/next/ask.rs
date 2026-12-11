//! The ask-or-do line in the frame: a window action, a project command or a
//! request to the Producer, typed or spoken.
use crossbeam_channel::Receiver;
use egui::{Key, Modifiers, Popup, Rect, Ui};
use serde_json::{Map, Value};

use crate::agent::Who;
use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::command::{At, Author, Command, Refusal, Transaction};
use crate::conductor::Done;
use crate::ui::{probe, producer::Talk};

use super::{Selection, Workspace, state::View, tokens};

/// Rows the popup lists before its last one, "Ask the Producer".
const SUGGESTIONS: usize = 8;

/// What the window does itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Show(View),
    Undo,
    Redo,
    Save,
}

const ACTIONS: [(&str, Action); 7] = [
    ("undo", Action::Undo),
    ("redo", Action::Redo),
    ("save", Action::Save),
    ("scenes", Action::Show(View::Scenes)),
    ("timeline", Action::Show(View::Timeline)),
    ("stage", Action::Show(View::Stage)),
    ("studio", Action::Show(View::Studio)),
];

#[derive(Debug, PartialEq)]
pub(super) enum Ask {
    Action(Action),
    Command(Command),
    Producer(String),
}

/// What `text` asks for. A leading slash forces a command or an action, and
/// then a mistake is an error; without it, text runs as a command only when
/// its first words name one and the rest are its arguments (`key=value` or a
/// JSON object), so "play some jazz" goes to the Producer. A command's
/// missing `track` or `clip` comes from the selection.
pub(super) fn parse(text: &str, selection: Selection) -> Result<Ask, String> {
    let text = text.trim();
    let forced = text.starts_with('/');
    let body = text.trim_start_matches('/').trim();
    let words = body.split_whitespace().count();
    let mut refusal = None;
    for n in (1..=words).rev() {
        let name = words_of(body, n).join("_").to_lowercase();
        let rest = after_words(body, n);
        if let Some((_, action)) = ACTIONS.iter().find(|(a, _)| *a == name) {
            if rest.is_empty() {
                return Ok(Ask::Action(*action));
            }
            refusal.get_or_insert_with(|| format!("{name} takes no arguments"));
        } else if COMMAND_TOOLS.contains_key(&name) {
            match arguments(&name, rest)
                .and_then(|a| from_named(&name, selected(&name, a, selection)))
            {
                Ok(cmd) => return Ok(Ask::Command(cmd)),
                Err(why) => {
                    refusal.get_or_insert(why);
                }
            }
        }
    }
    match (forced, refusal) {
        (false, _) => Ok(Ask::Producer(text.to_string())),
        (true, Some(why)) => Err(why),
        (true, None) => Err(format!(
            "unknown command {}",
            words_of(body, 1).first().copied().unwrap_or_default()
        )),
    }
}

fn words_of(text: &str, n: usize) -> Vec<&str> {
    text.split_whitespace().take(n).collect()
}

fn after_words(text: &str, n: usize) -> &str {
    let mut rest = text.trim_start();
    for _ in 0..n {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        rest = rest[end..].trim_start();
    }
    rest.trim_end()
}

/// `key=value` pairs separated by spaces outside quotes and brackets. A
/// value is JSON (a number, `true`, a quoted string, a list) unless the
/// argument takes a string, which may then go unquoted.
fn arguments(name: &str, rest: &str) -> Result<Map<String, Value>, String> {
    if rest.starts_with('{') {
        return serde_json::from_str(rest).map_err(|why| format!("arguments as JSON: {why}"));
    }
    let fields = &COMMAND_TOOLS[name].parameters["properties"];
    let mut args = Map::new();
    for token in tokens(rest) {
        let (key, raw) = token
            .split_once('=')
            .ok_or_else(|| format!("{name} expects key=value, not {token}"))?;
        let text = match &fields[key]["type"] {
            Value::String(t) => t == "string",
            Value::Array(types) => types.iter().any(|t| t == "string"),
            _ => false,
        };
        let value = match serde_json::from_str::<Value>(raw) {
            Ok(value) if value.is_string() || !text => value,
            _ => Value::String(raw.to_string()),
        };
        args.insert(key.to_string(), value);
    }
    Ok(args)
}

fn tokens(text: &str) -> Vec<&str> {
    let (mut out, mut start, mut depth, mut quoted) = (Vec::new(), None, 0i32, false);
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '[' | '{' if !quoted => depth += 1,
            ']' | '}' if !quoted => depth -= 1,
            c if c.is_whitespace() && !quoted && depth <= 0 => {
                if let Some(s) = start.take() {
                    out.push(&text[s..i]);
                }
                continue;
            }
            _ => {}
        }
        start.get_or_insert(i);
    }
    out.extend(start.map(|s| &text[s..]));
    out
}

fn selected(name: &str, mut args: Map<String, Value>, selection: Selection) -> Map<String, Value> {
    let (track, clip) = match selection {
        Selection::None => (None, None),
        Selection::Track(t) => (Some(t), None),
        Selection::Clip(t, c) => (Some(t), Some(c)),
    };
    let required = COMMAND_TOOLS[name].parameters["required"].as_array();
    for (key, id) in [("track", track.map(|t| t.0)), ("clip", clip.map(|c| c.0))] {
        let needed = required.is_some_and(|r| r.iter().any(|f| f == key));
        if let Some(id) = id.filter(|_| needed && !args.contains_key(key)) {
            args.insert(key.into(), Value::from(id));
        }
    }
    args
}

/// Actions and commands whose names begin with, or else contain, the words typed so far.
pub(super) fn suggestions(text: &str) -> Vec<&'static str> {
    let body = text.trim().trim_start_matches('/');
    let typed = body.split(char::is_whitespace).take(3).collect::<Vec<_>>();
    let query = typed
        .iter()
        .filter(|w| !w.contains('='))
        .copied()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let names = ACTIONS
        .iter()
        .map(|(name, _)| *name)
        .chain(COMMAND_TOOLS.keys().map(String::as_str));
    let (mut first, mut later): (Vec<_>, Vec<_>) = names
        .filter(|n| n.contains(query.as_str()))
        .partition(|n| n.starts_with(query.as_str()));
    first.append(&mut later);
    first.truncate(SUGGESTIONS);
    first
}

#[derive(Default)]
pub(super) struct Line {
    text: String,
    talk: Talk,
    error: String,
    sent: Option<Receiver<Result<Done, Refusal>>>,
    /// The Producer's lines before the last request from this line.
    asked: Option<usize>,
    /// Where the suggestions were last frame, so a click on one keeps them open.
    popup: Option<Rect>,
}

impl Line {
    pub(super) fn show(&mut self, ui: &mut Ui, space: &Workspace) -> Option<Action> {
        let id = egui::Id::unique("ask.input");
        if ui.is_enabled() && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        if let Some(Ok(result)) = self.sent.as_ref().map(Receiver::try_recv) {
            self.sent = None;
            if let Err(why) = result {
                self.error = why.to_string();
            }
        }
        let focused = ui.memory(|m| m.has_focus(id));
        let submit = ui.is_enabled() && focused && ui.input(|i| i.key_pressed(Key::Enter));
        let always_ask = ui.input(|i| i.modifiers.shift);
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.text)
                .id(id)
                .hint_text("Ask the band or type a command  ·  Ctrl+K")
                .desired_width(tokens::ASK_WIDTH.min(ui.available_width())),
        );
        probe::identify(&field, "ask.input");
        if field.changed() {
            self.error.clear();
        }
        if focused && ui.input(|i| i.key_pressed(Key::Escape)) {
            field.surrender_focus();
        }
        let mut action = None;
        if submit && !self.text.trim().is_empty() {
            let ask = if always_ask {
                Ok(Ask::Producer(self.text.trim().to_string()))
            } else {
                parse(&self.text, space.selection)
            };
            action = self.run(ask, space);
        }
        let pointer = ui.ctx().pointer_hover_pos();
        let hovered = self
            .popup
            .is_some_and(|r| pointer.is_some_and(|p| r.contains(p)));
        let open = !self.text.trim().is_empty() && (focused || hovered);
        let mut chosen = None;
        let popup = Popup::from_response(&field)
            .id(id.with("suggestions"))
            .open(open)
            .show(|ui| {
                for name in suggestions(&self.text) {
                    let row = ui.selectable_label(false, name);
                    probe::identify(&row, &format!("ask.suggest.{name}"));
                    if row.clicked() {
                        chosen = Some(Some(name));
                    }
                }
                let row = ui.selectable_label(false, "Ask the Producer");
                probe::identify(&row, "ask.suggest.producer");
                if row.clicked() {
                    chosen = Some(None);
                }
            });
        self.popup = popup.map(|p| p.response.rect);
        match chosen {
            Some(Some(name)) => {
                self.text = format!("/{name} ");
                ui.memory_mut(|m| m.request_focus(id));
            }
            Some(None) => {
                action = self.run(Ok(Ask::Producer(self.text.trim().to_string())), space);
            }
            None => {}
        }
        let level = self.talk.button(ui, &space.agent);
        if level.is_some() {
            ui.label("Listening");
        } else if !self.talk.error().is_empty() {
            ui.label(self.talk.error());
        }
        if !self.error.is_empty() {
            let why = ui.colored_label(tokens::METER_CLIP, &self.error);
            probe::identify(&why, "ask.error");
        } else if let Some(from) = self.asked {
            let (busy, reply) = space.agent.status(|s| {
                // Its own words, else what happened to the turn.
                let new = s.lines.get(from..).unwrap_or_default();
                let reply = [Who::Producer, Who::Note]
                    .into_iter()
                    .find_map(|who| new.iter().rev().find(|l| l.who == who));
                (s.busy, reply.map(|l| l.text.clone()))
            });
            let line = match (busy, reply) {
                (true, _) => "The Producer is working".to_string(),
                (false, Some(reply)) => reply,
                (false, None) => String::new(),
            };
            if !line.is_empty() {
                let shown = ui.colored_label(tokens::AGENT_TEXT, &line);
                probe::identify(&shown, "ask.status");
            }
        }
        action
    }

    fn run(&mut self, ask: Result<Ask, String>, space: &Workspace) -> Option<Action> {
        self.error.clear();
        let action = match ask {
            Err(why) => {
                self.error = why;
                return None;
            }
            Ok(Ask::Action(action)) => Some(action),
            Ok(Ask::Command(cmd)) => {
                self.sent = Some(space.handle.submit(Transaction {
                    author: Author::User,
                    label: self.text.trim().trim_start_matches('/').to_string(),
                    at: At::Now,
                    cmds: vec![cmd],
                }));
                None
            }
            Ok(Ask::Producer(text)) => {
                self.asked = Some(space.agent.status(|s| s.lines.len()));
                space.agent.prompt(&text);
                None
            }
        };
        self.text.clear();
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClipId, TrackId};

    fn ask(text: &str) -> Result<Ask, String> {
        parse(text, Selection::None)
    }

    #[test]
    fn distinguishes_commands_actions_and_conversation() {
        assert_eq!(ask("play"), Ok(Ask::Command(Command::Play)));
        assert_eq!(
            ask("/set_tempo {\"bpm\":95}"),
            Ok(Ask::Command(Command::SetTempo { bpm: 95.0 }))
        );
        assert_eq!(
            ask("set tempo bpm=95"),
            Ok(Ask::Command(Command::SetTempo { bpm: 95.0 }))
        );
        assert_eq!(ask("undo"), Ok(Ask::Action(Action::Undo)));
        assert_eq!(ask("/Stage"), Ok(Ask::Action(Action::Show(View::Stage))));
        assert_eq!(ask(" save "), Ok(Ask::Action(Action::Save)));
        for request in [
            "play some jazz",
            "undo the drums",
            "add track",
            "make it darker",
        ] {
            assert_eq!(ask(request), Ok(Ask::Producer(request.into())));
        }
    }

    #[test]
    fn a_slash_turns_mistakes_into_reasons() {
        assert!(ask("/play some jazz").unwrap_err().contains("key=value"));
        assert_eq!(ask("/missing"), Err("unknown command missing".into()));
        assert_eq!(ask("/undo twice"), Err("undo takes no arguments".into()));
        assert!(ask("/set_tempo").is_err());
        assert!(ask("/set_tempo bpm=fast").is_err());
    }

    #[test]
    fn string_arguments_need_no_quotes_and_quotes_keep_spaces() {
        let track = |name: &str| Command::AddTrack {
            name: name.into(),
            role: None,
        };
        assert_eq!(ask("/add_track name=808"), Ok(Ask::Command(track("808"))));
        assert_eq!(
            ask("add track name=\"Lead synth\""),
            Ok(Ask::Command(track("Lead synth")))
        );
        assert_eq!(
            tokens(r#"a=1 notes=[{"start": 0}, {"start": 1}] b="x y""#),
            ["a=1", r#"notes=[{"start": 0}, {"start": 1}]"#, r#"b="x y""#]
        );
    }

    #[test]
    fn a_missing_track_or_clip_comes_from_the_selection() {
        let clip = Selection::Clip(TrackId(2), ClipId(5));
        assert_eq!(
            parse("remove track", Selection::Track(TrackId(3))),
            Ok(Ask::Command(Command::RemoveTrack { track: TrackId(3) }))
        );
        assert_eq!(
            parse("/remove_clip", clip),
            Ok(Ask::Command(Command::RemoveClip { clip: ClipId(5) }))
        );
        assert_eq!(
            parse("remove track track=1", clip),
            Ok(Ask::Command(Command::RemoveTrack { track: TrackId(1) }))
        );
        // An optional track is never guessed: recording disarms.
        assert_eq!(
            parse("record", clip),
            Ok(Ask::Command(Command::Record { track: None }))
        );
    }

    #[test]
    fn suggestions_list_prefix_matches_first() {
        assert_eq!(suggestions(""), Vec::<&str>::new());
        let tempo = suggestions("/set_tem");
        assert_eq!(tempo.first(), Some(&"set_tempo"));
        let track = suggestions("add tr");
        assert_eq!(track.first(), Some(&"add_track"));
        assert!(suggestions("track").iter().all(|n| n.contains("track")));
        assert!(suggestions("stage").contains(&"stage"));
        assert!(suggestions("e").len() <= SUGGESTIONS);
        assert_eq!(suggestions("set_tempo bpm=90").first(), Some(&"set_tempo"));
    }
}
