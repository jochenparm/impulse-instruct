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
    Duplicate,
    Group,
    Split,
    Join,
    SelectNotes,
    Grid(GridAction),
    Notes(NoteAction),
    Draw,
    Undo,
    Redo,
    Create(Create),
    PlayStop,
    SwitchView,
    Automation,
    Detail,
    Mixer,
    Browser,
    Shortcuts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Create {
    Track,
    AudioTrack,
    Return,
    Scene,
    Clip,
    Locator,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteAction {
    Quantize,
    Transpose(Interval),
    Nudge(Nudge),
    Delete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Nudge {
    Earlier,
    Later,
    Shorten,
    Lengthen,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GridAction {
    Narrow,
    Widen,
    Toggle,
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
            Self::Duplicate => ("Edit", "edit.duplicate", "Duplicate", key(CMD, Key::D)),
            Self::Group => ("Edit", "edit.group", "Group tracks", key(CMD, Key::G)),
            Self::Split => ("Edit", "edit.split", "Split placements", key(CMD, Key::E)),
            Self::Join => ("Edit", "edit.join", "Join placements", key(CMD, Key::J)),
            Self::SelectNotes => (
                "Notes",
                "notes.select",
                "Select all notes",
                key(CMD, Key::A),
            ),
            Self::Grid(action) => {
                let (id, label, code) = match action {
                    GridAction::Narrow => ("notes.narrow", "Narrow the grid", Key::Num1),
                    GridAction::Widen => ("notes.widen", "Widen the grid", Key::Num2),
                    GridAction::Toggle => ("notes.snap", "Toggle snapping", Key::Num4),
                };
                ("Notes", id, label, key(CMD, code))
            }
            Self::Draw => (
                "Edit",
                "edit.draw",
                "Draw mode",
                key(Modifiers::NONE, Key::B),
            ),
            Self::Notes(action) => {
                let (id, label, modifiers, key_code) = match action {
                    NoteAction::Nudge(nudge) => match nudge {
                        Nudge::Earlier => (
                            "notes.earlier",
                            "Move left by one step",
                            Modifiers::NONE,
                            Key::ArrowLeft,
                        ),
                        Nudge::Later => (
                            "notes.later",
                            "Move right by one step",
                            Modifiers::NONE,
                            Key::ArrowRight,
                        ),
                        Nudge::Shorten => (
                            "notes.shorten",
                            "Shorten by one step",
                            Modifiers::SHIFT,
                            Key::ArrowLeft,
                        ),
                        Nudge::Lengthen => (
                            "notes.lengthen",
                            "Lengthen by one step",
                            Modifiers::SHIFT,
                            Key::ArrowRight,
                        ),
                    },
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
                let group = if matches!(action, NoteAction::Nudge(_) | NoteAction::Transpose(_)) {
                    "Notes"
                } else {
                    "Edit"
                };
                (group, id, label, key(modifiers, key_code))
            }
            Self::Undo => ("Edit", "edit.undo", "Undo", key(CMD, Key::Z)),
            Self::Redo => ("Edit", "edit.redo", "Redo", key(SHIFT_CMD, Key::Z)),
            Self::Create(Create::Track) => (
                "Create",
                "create.track",
                "MIDI track",
                key(SHIFT_CMD, Key::T),
            ),
            Self::Create(Create::AudioTrack) => {
                ("Create", "create.audio_track", "Audio track", None)
            }
            Self::Create(Create::Return) => (
                "Create",
                "create.return",
                "Return track",
                key(ALT_CMD, Key::T),
            ),
            Self::Create(Create::Scene) => ("Create", "create.scene", "Scene", key(CMD, Key::I)),
            Self::Create(Create::Clip) => (
                "Create",
                "create.clip",
                "Empty clip in the selected slot",
                key(SHIFT_CMD, Key::M),
            ),
            Self::Create(Create::Locator) => (
                "Create",
                "create.locator",
                "Add locator",
                key(Modifiers::SHIFT, Key::L),
            ),
            Self::PlayStop => (
                "View",
                "view.play_stop",
                "Play or stop",
                key(Modifiers::NONE, Key::Space),
            ),
            Self::Automation => (
                "View",
                "view.automation",
                "Show or hide Timeline automation",
                key(Modifiers::NONE, Key::A),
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
/// The keyboard sheet adds the editor-specific bindings between Create and View
/// to balance the two columns at desktop widths.
pub(crate) const SHEET_GROUPS: [&str; 6] = ["File", "Edit", "Create", "Notes", "View", "Help"];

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
    Action::Duplicate,
    Action::Group,
    Action::Split,
    Action::Join,
    Action::SelectNotes,
    Action::Grid(GridAction::Narrow),
    Action::Grid(GridAction::Widen),
    Action::Grid(GridAction::Toggle),
    Action::Notes(NoteAction::Nudge(Nudge::Earlier)),
    Action::Notes(NoteAction::Nudge(Nudge::Later)),
    Action::Notes(NoteAction::Nudge(Nudge::Shorten)),
    Action::Notes(NoteAction::Nudge(Nudge::Lengthen)),
    Action::Draw,
    Action::Create(Create::Track),
    Action::Create(Create::AudioTrack),
    Action::Create(Create::Return),
    Action::Create(Create::Scene),
    Action::Create(Create::Clip),
    Action::Create(Create::Locator),
    Action::SwitchView,
    Action::Automation,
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
    let notes = [NoteAction::Quantize]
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
    let quantize = Action::Notes(NoteAction::Quantize);
    if quantize.entry().item_in(ui, enabled, scope) {
        choice = Some(quantize);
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
        if self.key.modifiers.is_none()
            && !matches!(self.key.logical_key, Key::ArrowLeft | Key::ArrowRight)
        {
            self.key.logical_key.symbol_or_name().into()
        } else {
            // Use “Left” and “Right” with or without Shift. The keycap font
            // doesn't have egui's triangle symbols for the unmodified keys.
            ctx.format_shortcut(&self.key)
        }
    }
}

pub(crate) const ASK: Binding = Binding {
    id: "view.ask",
    label: "Focus Ask",
    key: KeyboardShortcut::new(CMD, Key::K),
};
pub(crate) const RECORD: Binding = Binding {
    id: "view.record",
    label: "Record in this view",
    key: KeyboardShortcut::new(Modifiers::SHIFT, Key::F9),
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
        [ASK, TALK, RECORD, LIBRARY_SEARCH, SEARCH]
            .into_iter()
            .filter(move |_| group == "View"),
    )
}

/// The shell and a popup that owns the keyboard must agree on every modifier.
fn key_press(event: &Event) -> Option<(Action, bool)> {
    let Event::Key {
        key,
        modifiers,
        pressed: true,
        repeat,
        ..
    } = event
    else {
        return None;
    };
    // Keep the original track shortcut as an alias.
    let action = if *key == Key::T && modifiers.matches_exact(CMD) {
        Action::Create(Create::Track)
    } else {
        entries()
            .find(|e| {
                e.key
                    .is_some_and(|s| s.logical_key == *key && modifiers.matches_exact(s.modifiers))
            })?
            .action
    };
    Some((action, *repeat))
}

/// Take only the popup's own shortcut. Discard its repeats and leave other keys alone.
pub(crate) fn consume(ctx: &Context, action: Action) -> bool {
    ctx.input_mut(|input| {
        let mut pressed = false;
        input.events.retain(|event| {
            if let Some((key, repeat)) = key_press(event)
                && key == action
            {
                pressed |= !repeat;
                return false;
            }
            true
        });
        pressed
    })
}

/// Remove repeats as well as the initial press so a held Space never reaches a focused button.
pub(crate) fn pressed(
    ctx: &Context,
    editor_enabled: impl Fn(Action) -> bool,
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

            let Some((action, repeat)) = key_press(event) else {
                return true;
            };
            match action {
                // Dispatch will apply Select All first and recheck the selection.
                Action::Notes(_) if actions.contains(&Action::SelectNotes) => {}
                Action::Notes(_) | Action::Grid(_) | Action::SelectNotes
                    if !editor_enabled(action) =>
                {
                    return true;
                }
                _ => {}
            }
            if !repeat {
                actions.push(action);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_takes_only_its_exact_shortcut_once() {
        let ctx = Context::default();
        let add = Action::Create(Create::Clip);
        let event = |modifiers, repeat| Event::Key {
            key: Key::M,
            modifiers,
            physical_key: None,
            pressed: true,
            repeat,
        };
        let extra = event(SHIFT_CMD.plus(Modifiers::ALT), false);
        let other = event(ALT_CMD, false);
        ctx.input_mut(|i| i.events = vec![extra.clone(), other.clone(), event(SHIFT_CMD, true)]);
        assert!(!consume(&ctx, add));
        ctx.input_mut(|i| {
            i.events
                .extend([event(SHIFT_CMD, false), event(SHIFT_CMD, true)])
        });
        assert!(consume(&ctx, add));
        assert!(!consume(&ctx, add));
        ctx.input(|i| assert_eq!(i.events, [extra, other]));
        assert!(pressed(&ctx, |_| true, |_| false) == [Action::Mixer]);
    }

    #[test]
    fn create_keys_use_exact_modifiers() {
        let ctx = Context::default();
        let raw = egui::RawInput {
            events: [
                (Key::T, CMD),
                (Key::T, SHIFT_CMD),
                (Key::T, ALT_CMD),
                (Key::I, CMD),
                (Key::M, SHIFT_CMD),
                (Key::M, ALT_CMD),
            ]
            .into_iter()
            .flat_map(|(key, modifiers)| {
                [true, false].map(|pressed| Event::Key {
                    key,
                    modifiers,
                    physical_key: None,
                    pressed,
                    repeat: false,
                })
            })
            .collect(),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(raw, |ui| {
            actions.extend(pressed(ui.ctx(), |_| true, |_| false));
        });
        output.textures_delta.clear();
        assert!(
            actions
                == [
                    Action::Create(Create::Track),
                    Action::Create(Create::Track),
                    Action::Create(Create::Return),
                    Action::Create(Create::Scene),
                    Action::Create(Create::Clip),
                    Action::Mixer
                ]
        );
    }

    #[test]
    fn note_arrow_keycaps_use_the_same_names_with_and_without_shift() {
        let ctx = Context::default();
        let names = bindings("Notes")
            .filter(|b| matches!(b.key.logical_key, Key::ArrowLeft | Key::ArrowRight))
            .map(|b| b.keycap(&ctx))
            .collect::<Vec<_>>();
        assert_eq!(names, ["Left", "Right", "Shift+Left", "Shift+Right"]);
    }

    #[test]
    fn select_all_can_be_followed_by_an_arrow_in_the_same_input_packet() {
        let ctx = Context::default();
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            modifiers,
            pressed: true,
            repeat: false,
        };
        let raw = egui::RawInput {
            events: vec![key(Key::A, CMD), key(Key::ArrowRight, Modifiers::NONE)],
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(raw, |ui| {
            actions.extend(pressed(ui.ctx(), |a| a == Action::SelectNotes, |_| false));
        });
        output.textures_delta.clear();
        assert!(
            actions
                == [
                    Action::SelectNotes,
                    Action::Notes(NoteAction::Nudge(Nudge::Later))
                ]
        );
    }
}
