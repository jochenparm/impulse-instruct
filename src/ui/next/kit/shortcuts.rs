//! Window commands shared by the menu bar, key dispatcher and shortcut sheet.
use egui::{Context, Event, Key, KeyboardShortcut, Modifiers, Ui};

use crate::ui::probe;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    New,
    Open,
    Checkpoint,
    DuplicateProject,
    Export,
    Midi,
    AudioSetup,
    Copy,
    Paste,
    Split,
    Join,
    Notes(NoteAction),
    Draw,
    Undo,
    Redo,
    AddTrack,
    AddScene,
    AddLocator,
    PlayStop,
    SwitchView,
    Detail,
    Mixer,
    Browser,
    Shortcuts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteAction {
    Duplicate,
    Quantize,
    Transpose(Interval),
    Delete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interval {
    Up = 1,
    Down = -1,
    OctaveUp = 12,
    OctaveDown = -12,
}

#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub action: Action,
    pub group: &'static str,
    pub id: &'static str,
    pub label: &'static str,
    pub key: Option<KeyboardShortcut>,
}

const fn key(modifiers: Modifiers, key: Key) -> Option<KeyboardShortcut> {
    Some(KeyboardShortcut::new(modifiers, key))
}
const CMD: Modifiers = Modifiers::COMMAND;
const SHIFT_CMD: Modifiers = CMD.plus(Modifiers::SHIFT);
const ALT_CMD: Modifiers = CMD.plus(Modifiers::ALT);

impl Action {
    pub(crate) const fn entry(self) -> Entry {
        let (group, id, label, key) = match self {
            Self::New => ("File", "file.new", "New project", key(CMD, Key::N)),
            Self::Open => ("File", "file.open", "Open project…", key(CMD, Key::O)),
            Self::Checkpoint => ("File", "file.checkpoint", "Checkpoint…", key(CMD, Key::S)),
            Self::DuplicateProject => (
                "File",
                "file.duplicate",
                "Duplicate project as…",
                key(SHIFT_CMD, Key::S),
            ),
            Self::Export => ("File", "file.audio", "Export audio…", None),
            Self::Midi => ("File", "file.midi", "MIDI files…", None),
            Self::AudioSetup => ("File", "file.setup", "Audio setup", None),
            Self::Copy => ("Edit", "edit.copy", "Copy", key(CMD, Key::C)),
            Self::Paste => ("Edit", "edit.paste", "Paste", key(CMD, Key::V)),
            Self::Split => ("Edit", "edit.split", "Split placements", key(CMD, Key::E)),
            Self::Join => ("Edit", "edit.join", "Join placements", key(CMD, Key::J)),
            Self::Draw => (
                "Edit",
                "edit.draw",
                "Draw mode",
                key(Modifiers::NONE, Key::B),
            ),
            Self::Notes(action) => {
                let (id, label, modifiers, key_code) = match action {
                    NoteAction::Duplicate => ("edit.duplicate", "Duplicate", CMD, Key::D),
                    NoteAction::Quantize => ("edit.quantize", "Quantize…", CMD, Key::U),
                    NoteAction::Delete => ("edit.delete", "Delete", Modifiers::NONE, Key::Delete),
                    NoteAction::Transpose(interval) => match interval {
                        Interval::Up => ("edit.semitone_up", "Up a semitone", CMD, Key::ArrowUp),
                        Interval::Down => {
                            ("edit.semitone_down", "Down a semitone", CMD, Key::ArrowDown)
                        }
                        Interval::OctaveUp => {
                            ("edit.octave_up", "Up an octave", SHIFT_CMD, Key::ArrowUp)
                        }
                        Interval::OctaveDown => (
                            "edit.octave_down",
                            "Down an octave",
                            SHIFT_CMD,
                            Key::ArrowDown,
                        ),
                    },
                };
                ("Edit", id, label, key(modifiers, key_code))
            }
            Self::Undo => ("Edit", "edit.undo", "Undo", key(CMD, Key::Z)),
            Self::Redo => ("Edit", "edit.redo", "Redo", key(SHIFT_CMD, Key::Z)),
            Self::AddTrack => ("Create", "create.track", "Add track", key(CMD, Key::T)),
            Self::AddLocator => (
                "Create",
                "create.locator",
                "Add locator",
                key(Modifiers::SHIFT, Key::L),
            ),
            Self::AddScene => ("Create", "create.scene", "Add scene", None),
            Self::PlayStop => (
                "View",
                "view.play_stop",
                "Play or stop",
                key(Modifiers::NONE, Key::Space),
            ),
            Self::SwitchView => (
                "View",
                "view.switch",
                "Scenes or Timeline",
                key(Modifiers::NONE, Key::Tab),
            ),
            Self::Mixer => (
                "View",
                "view.mixer",
                "Show or hide Mixer",
                key(ALT_CMD, Key::M),
            ),
            Self::Detail => (
                "View",
                "view.detail",
                "Show or hide Detail",
                key(ALT_CMD, Key::L),
            ),
            Self::Browser => (
                "View",
                "view.library",
                "Show or hide the library",
                key(ALT_CMD, Key::B),
            ),
            Self::Shortcuts => (
                "Help",
                "help.shortcuts",
                "Keyboard shortcuts",
                key(Modifiers::NONE, Key::F1),
            ),
        };
        Entry {
            action: self,
            group,
            id,
            label,
            key,
        }
    }
}

pub(crate) const GROUPS: [&str; 5] = ["File", "Edit", "Create", "View", "Help"];

const ACTIONS: &[Action] = &[
    Action::New,
    Action::Open,
    Action::Checkpoint,
    Action::DuplicateProject,
    Action::Export,
    Action::Midi,
    Action::AudioSetup,
    Action::Undo,
    Action::Redo,
    Action::Copy,
    Action::Paste,
    Action::Split,
    Action::Join,
    Action::Draw,
    Action::AddTrack,
    Action::AddScene,
    Action::AddLocator,
    Action::SwitchView,
    Action::Detail,
    Action::Mixer,
    Action::Browser,
    Action::PlayStop,
    Action::Shortcuts,
];

const TRANSPOSE: [Interval; 4] = [
    Interval::Up,
    Interval::Down,
    Interval::OctaveUp,
    Interval::OctaveDown,
];

pub(crate) fn entries() -> impl Iterator<Item = Entry> {
    let notes = [NoteAction::Duplicate, NoteAction::Quantize]
        .into_iter()
        .chain(TRANSPOSE.map(NoteAction::Transpose))
        .chain([NoteAction::Delete]);
    ACTIONS
        .iter()
        .copied()
        .chain(notes.map(Action::Notes))
        .map(Action::entry)
}

pub(crate) fn note_items(ui: &mut Ui, enabled: bool, scope: &str) -> Option<Action> {
    let mut choice = None;
    for action in [NoteAction::Duplicate, NoteAction::Quantize] {
        let entry = Action::Notes(action).entry();
        if entry.item_in(ui, enabled, scope) {
            choice = Some(entry.action);
        }
    }
    ui.add_enabled_ui(enabled, |ui| {
        let menu = ui.menu_button("Transpose", |ui| {
            for interval in TRANSPOSE {
                let entry = Action::Notes(NoteAction::Transpose(interval)).entry();
                if entry.item_in(ui, true, scope) {
                    choice = Some(entry.action);
                }
            }
        });
        probe::identify(&menu.response, &format!("{scope}.edit.transpose"));
    });
    let mut delete = Action::Notes(NoteAction::Delete).entry();
    if scope == "context" {
        delete.id = "remove";
    }
    if delete.item_in(ui, enabled, scope) {
        choice = Some(delete.action);
    }
    choice
}

/// A live key binding shown in Help. Some keys belong to a particular widget
/// (or are held rather than pressed) and are handled there, not by the menus.
#[derive(Clone, Copy)]
pub(crate) struct Binding {
    pub id: &'static str,
    pub label: &'static str,
    pub key: KeyboardShortcut,
}

impl Binding {
    /// egui's consume_shortcut accepts extra Shift and Alt modifiers.
    /// Match each key event exactly, as the menu shortcut dispatcher does.
    pub fn consume_exact(self, input: &mut egui::InputState) -> bool {
        let mut matched = false;
        input.events.retain(|event| {
            let Event::Key {
                key,
                modifiers,
                pressed: true,
                repeat,
                ..
            } = event
            else {
                return true;
            };
            if self.key.logical_key == *key && modifiers.matches_exact(self.key.modifiers) {
                matched |= !repeat;
                return false;
            }
            true
        });
        matched
    }

    pub fn keycap(self, ctx: &Context) -> String {
        if self.key.modifiers.is_none() {
            self.key.logical_key.symbol_or_name().into()
        } else {
            ctx.format_shortcut(&self.key)
        }
    }
}

pub(crate) const ASK: Binding = Binding {
    id: "view.ask",
    label: "Focus Ask",
    key: KeyboardShortcut::new(CMD, Key::K),
};
pub(crate) const TALK: Binding = Binding {
    id: "view.talk",
    label: "Push-to-talk (hold)",
    key: KeyboardShortcut::new(Modifiers::NONE, Key::F9),
};
pub(crate) const LIBRARY_SEARCH: Binding = Binding {
    id: "view.library_search",
    label: "Open and search the library",
    key: KeyboardShortcut::new(CMD, Key::F),
};
pub(crate) const SEARCH: Binding = Binding {
    id: "view.search",
    label: "Search the library (while open)",
    key: KeyboardShortcut::new(Modifiers::NONE, Key::Slash),
};

pub(crate) fn bindings(group: &str) -> impl Iterator<Item = Binding> {
    let menu = entries().filter(move |e| e.group == group).filter_map(|e| {
        Some(Binding {
            id: e.id,
            label: e.label,
            key: e.key?,
        })
    });
    menu.chain(
        [ASK, TALK, LIBRARY_SEARCH, SEARCH]
            .into_iter()
            .filter(move |_| group == "View"),
    )
}

/// Remove repeats as well as the initial press so a held Space never reaches a focused button.
pub(crate) fn pressed(
    ctx: &Context,
    notes: bool,
    clipboard_owns: impl Fn(&str) -> bool,
) -> Vec<Action> {
    ctx.input_mut(|input| {
        let mut actions = Vec::new();
        input.events.retain(|event| {
            // Native window backends translate the platform's shortcuts into clipboard events.
            match event {
                Event::Copy => {
                    actions.push(Action::Copy);
                    return false;
                }
                Event::Paste(text) if clipboard_owns(text) => {
                    actions.push(Action::Paste);
                    return false;
                }
                _ => {}
            }

            let Event::Key {
                key,
                modifiers,
                pressed: true,
                repeat,
                ..
            } = event
            else {
                return true;
            };
            let Some(entry) = entries().find(|e| {
                e.key
                    .is_some_and(|s| s.logical_key == *key && modifiers.matches_exact(s.modifiers))
            }) else {
                return true;
            };
            if matches!(entry.action, Action::Notes(_)) && !notes {
                return true;
            }
            if !repeat {
                actions.push(entry.action);
            }
            false
        });
        actions
    })
}

impl Entry {
    pub(crate) fn button(self, ui: &mut Ui, enabled: bool, scope: &str) -> egui::Response {
        let mut button = egui::Button::new(self.label);
        if let Some(key) = self.key {
            button = button.shortcut_text(ui.ctx().format_shortcut(&key));
        }
        let response = ui.add_enabled(enabled, button);
        probe::identify(&response, &format!("{scope}.{}", self.id));
        response
    }

    pub(crate) fn item_in(self, ui: &mut Ui, enabled: bool, scope: &str) -> bool {
        if self.button(ui, enabled, scope).clicked() {
            ui.close();
            true
        } else {
            false
        }
    }

    pub(crate) fn tip(self, ctx: &Context) -> String {
        match self.key {
            Some(key) => format!("{} ({})", self.label, ctx.format_shortcut(&key)),
            None => self.label.to_owned(),
        }
    }
}
