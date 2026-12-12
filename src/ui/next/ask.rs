//! The ask-or-do line in the frame: a window action, a project command or a
//! request to the Producer, typed or spoken.
use crossbeam_channel::{Receiver, TryRecvError};
use egui::text::{CCursor, CCursorRange};
use egui::widgets::text_edit::TextEditState;
use egui::{Align, Frame, Key, Layout, Margin, Popup, Rect, RichText, Stroke, Ui, Vec2, vec2};
use serde_json::{Map, Value};

use crate::agent::{self, Answer, Asked, Who, voice};
use crate::audio::capture::Recording;
use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::command::{At, Author, Command, Refusal, Transaction};
use crate::conductor::Done;
use crate::ui::{
    probe,
    producer::{Heard, Talk},
};

use super::{Selection, Workspace, kit, kit::icon::Icon, state::View, tokens as t};

/// Rows the popup lists before its last one, "Ask the Producer".
const SUGGESTIONS: usize = 8;

/// What the window does itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Show(View),
    Undo,
    Redo,
    Checkpoint,
}

const ACTIONS: [(&str, Action); 7] = [
    ("undo", Action::Undo),
    ("redo", Action::Redo),
    ("checkpoint", Action::Checkpoint),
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
        let takes = |kind: &str| match &fields[key]["type"] {
            Value::String(t) => t == kind,
            Value::Array(types) => types.iter().any(|t| t == kind),
            _ => false,
        };
        // Unquoted null clears a field that may be empty; "null" in quotes is text.
        let value = match serde_json::from_str::<Value>(raw) {
            Ok(Value::Null) if takes("null") => Value::Null,
            Ok(value) if value.is_string() || !takes("string") => value,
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

/// How a request's turn ended: the Producer's reply when it landed, else
/// what stopped it (a refusal, a cancel).
fn outcome((landed, lines): &Answer) -> String {
    let last = |who: Who| lines.iter().rev().find(|l| l.who == who);
    let (first, then) = if *landed {
        (Who::Producer, Who::Note)
    } else {
        (Who::Note, Who::Producer)
    };
    last(first)
        .or_else(|| last(then))
        .map_or_else(|| "The Producer said nothing".into(), |l| l.text.clone())
}

#[derive(Default)]
pub(super) struct Line {
    text: String,
    talk: Talk,
    error: String,
    sent: Option<Receiver<Result<Done, Refusal>>>,
    /// The last clip handed over, until it is heard or refused.
    heard: Option<Heard>,
    /// The last request from this line, typed or spoken, until its turn ends.
    asked: Option<Asked>,
    /// Whether that request was spoken.
    spoken: bool,
    /// Whether the clip on its way was said in the project open before.
    reopened: bool,
    /// A spoken request of the project open before, until its turn ends.
    before: Option<Receiver<Answer>>,
    /// How that turn ended.
    answer: Option<String>,
    /// Whether `error`, why what was said was not taken, arrived once the
    /// conductor had another project open: the line for that one shows it.
    passed: bool,
    /// Where the suggestions were last frame, so a click on one keeps them open.
    popup: Option<Rect>,
}

impl Line {
    pub(super) fn observe_window(&mut self, input: &egui::RawInput) {
        self.talk.observe_window(input);
    }

    /// The line as a recessed pill: speech mark, the field, what happened to
    /// the last entry, a stop while a request runs, the Ctrl K cap and the
    /// hold-to-talk pill. `epoch` is the project the window shows.
    pub(super) fn show(&mut self, ui: &mut Ui, space: &Workspace, epoch: u64) -> Option<Action> {
        let id = egui::Id::unique("ask.input");
        if ui.is_enabled() && ui.input_mut(|i| i.consume_shortcut(&kit::shortcuts::ASK.key)) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        if let Some(Ok(result)) = self.sent.as_ref().map(Receiver::try_recv) {
            self.sent = None;
            if let Err(why) = result {
                self.error = why.to_string();
            }
        }
        // Asked once something has arrived, so no switch is missed: a refusal
        // of what was said that arrives once the conductor has another
        // project open than this frame shows is for that project's line.
        let passed = || space.handle.view().epoch() != epoch;
        self.answered(passed);
        // How the last clip handed over went: heard, it is the request the
        // line follows; refused, the reason shows as a mistake does.
        if let Some(Ok(heard)) = self.heard.as_ref().map(Receiver::try_recv) {
            self.heard = None;
            match heard {
                Ok(asked) if self.reopened => self.before = Some(asked.answer),
                Ok(asked) => (self.asked, self.spoken) = (Some(asked), true),
                Err(why) => (self.error, self.passed) = (why, passed()),
            }
        }
        // What was said in the project before shows only if it was not taken.
        if let Some(Ok(answer)) = self.before.as_ref().map(Receiver::try_recv) {
            self.before = None;
            if !answer.0 {
                (self.error, self.passed) = (outcome(&answer), passed());
            }
        }
        let keys = ui.ctx().format_shortcut(&kit::shortcuts::ASK.key);
        let focused = ui.memory(|m| m.has_focus(id));
        // Shift as the Return itself came: it may be let go in the same frame.
        let enter = ui.input(|i| {
            i.events.iter().find_map(|event| match event {
                egui::Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    modifiers,
                    ..
                } => Some(modifiers.shift),
                _ => None,
            })
        });
        let submit = ui.is_enabled() && focused && enter.is_some();
        let always_ask = enter == Some(true);
        let mut action = None;
        // The key cap is a hint: it shows only once the line has its minimum without it.
        let cap = ui.available_width() - t::ASK_MIN_WIDTH
            >= kit::keycap_width(ui, &keys) + ui.spacing().item_spacing.x;
        let well = Frame::new()
            .fill(t::GROUND)
            .corner_radius(t::RADIUS_PILL)
            .inner_margin(Margin {
                left: t::SPACE_MD as i8,
                right: t::SPACE_XS as i8,
                top: t::SPACE_XS as i8,
                bottom: t::SPACE_XS as i8,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mic = egui::Button::new((Icon::Mic.text(), "hold F9"))
                        .fill(t::CONTROL)
                        .corner_radius(t::RADIUS_PILL)
                        .min_size(Vec2::splat(t::BUTTON_HEIGHT));
                    let (level, clip) = self.talk.press(ui, mic);
                    if let Some(clip) = clip {
                        self.spoke(&space.agent, epoch, clip);
                    }
                    if cap {
                        kit::keycap(ui, &keys);
                    }
                    if let Some(asked) = &self.asked
                        && kit::icon_button(
                            ui,
                            "ask.cancel",
                            "Stop the request",
                            Icon::Cancel,
                            false,
                        )
                        .clicked()
                    {
                        asked.cancel.cancel();
                    }
                    self.status(ui, level);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(Icon::Chat.text().color(t::TEXT_MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.text)
                                .id(id)
                                .frame(Frame::NONE)
                                .hint_text("Ask the band or type a command")
                                .align(egui::Align2::LEFT_CENTER)
                                .min_size(Vec2::splat(t::BUTTON_HEIGHT))
                                .desired_width(ui.available_width()),
                        )
                    })
                    .inner
                })
                .inner
            });
        let r = well.response.rect;
        let inset = r.height() * 0.5;
        ui.painter().line_segment(
            [
                r.left_top() + vec2(inset, t::HAIRLINE),
                r.right_top() + vec2(-inset, t::HAIRLINE),
            ],
            Stroke::new(t::HAIRLINE, t::WELL_EDGE),
        );
        let field = well.inner;
        probe::identify(&field, "ask.input");
        if field.changed() {
            self.error.clear();
        }
        if focused && ui.input(|i| i.key_pressed(Key::Escape)) {
            field.surrender_focus();
        }
        if submit && !self.text.trim().is_empty() {
            let ask = if always_ask {
                Ok(Ask::Producer(self.text.trim().to_string()))
            } else {
                parse(&self.text, space.selection.focus)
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
                // Like typing, a new text drops the error about the old one.
                self.error.clear();
                self.text = format!("/{name} ");
                let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
                let end = CCursor::new(self.text.chars().count());
                state.cursor.set_char_range(Some(CCursorRange::one(end)));
                state.store(ui.ctx(), id);
                ui.memory_mut(|m| m.request_focus(id));
            }
            Some(None) => {
                action = self.run(Ok(Ask::Producer(self.text.trim().to_string())), space);
            }
            None => {}
        }
        action
    }

    /// Keep how the last request's turn ended once it has; a spoken one
    /// not taken once another project is open ([`Line::passed`]) says why
    /// as the line opened next would.
    fn answered(&mut self, passed: impl Fn() -> bool) {
        let Some(asked) = &self.asked else { return };
        match asked.answer.try_recv() {
            Ok(answer) if self.spoken && !answer.0 && passed() => {
                (self.error, self.passed) = (outcome(&answer), true);
            }
            Ok(answer) => self.answer = Some(outcome(&answer)),
            Err(TryRecvError::Disconnected) => {
                self.answer = Some("The request was not answered".into());
            }
            Err(TryRecvError::Empty) => return,
        }
        self.asked = None;
    }

    /// One short line inside the pill: listening, a refusal, the request's state.
    fn status(&self, ui: &mut Ui, level: Option<f32>) {
        let (id, text, color) = if level.is_some() {
            ("ask.listening", "Listening", t::TEXT)
        } else if !self.talk.error().is_empty() {
            ("ask.talk.error", self.talk.error(), t::METER_CLIP)
        } else if !self.error.is_empty() {
            ("ask.error", self.error.as_str(), t::METER_CLIP)
        } else if self.asked.is_some() {
            ("ask.status", "The Producer is working", t::AGENT_TEXT)
        } else if let Some(answer) = &self.answer {
            ("ask.status", answer.as_str(), t::AGENT_TEXT)
        } else {
            return;
        };
        ui.scope(|ui| {
            // At most half of what the line has left, so the field keeps the rest.
            ui.set_max_width(ui.available_width() * 0.5);
            let shown = ui
                .add(egui::Label::new(RichText::new(text).size(t::CAPTION).color(color)).truncate())
                .on_hover_text(text);
            probe::identify(&shown, id);
        });
    }

    /// Only the newest submission's outcome is shown, typed or spoken, so
    /// each one first drops what the last left, also an outcome still to
    /// come. A microphone error or a refused clip belongs to its talk attempt
    /// and goes the same way.
    fn retire(&mut self) {
        self.talk.error.clear();
        self.heard = None;
        (self.error, self.passed) = (String::new(), false);
        self.sent = None;
        (self.asked, self.spoken) = (None, false);
        self.answer = None;
        (self.reopened, self.before) = (false, None);
    }

    /// The line for the project opened next: empty, but what was said here
    /// and is still on its way comes along, so that why it was not taken
    /// shows there, also when the last frame here took it. Nothing else of
    /// it does.
    pub(super) fn reopened(&mut self) -> Line {
        let spoken = self.asked.take().filter(|_| self.spoken);
        Line {
            heard: self.heard.take(),
            reopened: true,
            before: spoken.map(|asked| asked.answer).or(self.before.take()),
            error: if self.passed {
                std::mem::take(&mut self.error)
            } else {
                String::new()
            },
            ..Line::default()
        }
    }

    /// What was said while the talk key was held, in the project of
    /// `epoch`. A clip too short to be meant, which the agent ignores,
    /// leaves the line as it was.
    fn spoke(&mut self, agent: &agent::Handle, epoch: u64, clip: Recording) {
        if voice::meant(&clip) {
            self.hand_over(agent.hear(epoch, clip));
        }
    }

    /// A clip handed over is the newest submission.
    fn hand_over(&mut self, heard: Heard) {
        self.retire();
        self.heard = Some(heard);
    }

    fn run(&mut self, ask: Result<Ask, String>, space: &Workspace) -> Option<Action> {
        // A view switch changes only what the window shows, as its tab does,
        // so it leaves the line as it is; anything else, also one that ends
        // here, is the newest submission.
        if !matches!(ask, Ok(Ask::Action(Action::Show(_)))) {
            self.retire();
        }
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
                self.asked = Some(space.agent.ask(&text));
                None
            }
        };
        self.text.clear();
        action
    }
}

#[cfg(test)]
mod tests;
