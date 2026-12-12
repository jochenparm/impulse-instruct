use std::collections::BTreeMap;

use egui::{Sense, Ui};

use crate::command::digest::note_name;
use crate::command::{Command, DRUM_NAME_MAX, NoteSpec};
use crate::conductor::Handle;
use crate::model::{Clip, DrumName, SIXTEENTH, Track};

/// The General MIDI percussion names, 35 to 81.
const GENERAL_MIDI: [&str; 47] = [
    "Acoustic Bass Drum",
    "Bass Drum 1",
    "Side Stick",
    "Acoustic Snare",
    "Hand Clap",
    "Electric Snare",
    "Low Floor Tom",
    "Closed Hi-Hat",
    "High Floor Tom",
    "Pedal Hi-Hat",
    "Low Tom",
    "Open Hi-Hat",
    "Low-Mid Tom",
    "Hi-Mid Tom",
    "Crash Cymbal 1",
    "High Tom",
    "Ride Cymbal 1",
    "Chinese Cymbal",
    "Ride Bell",
    "Tambourine",
    "Splash Cymbal",
    "Cowbell",
    "Crash Cymbal 2",
    "Vibraslap",
    "Ride Cymbal 2",
    "Hi Bongo",
    "Low Bongo",
    "Mute Hi Conga",
    "Open Hi Conga",
    "Low Conga",
    "High Timbale",
    "Low Timbale",
    "High Agogo",
    "Low Agogo",
    "Cabasa",
    "Maracas",
    "Short Whistle",
    "Long Whistle",
    "Short Guiro",
    "Long Guiro",
    "Claves",
    "Hi Wood Block",
    "Low Wood Block",
    "Mute Cuica",
    "Open Cuica",
    "Mute Triangle",
    "Open Triangle",
];

/// A drum map naming the General MIDI percussion.
pub(crate) fn general_midi() -> Vec<DrumName> {
    (35..)
        .zip(GENERAL_MIDI)
        .map(|(pitch, name)| DrumName {
            pitch,
            name: name.into(),
        })
        .collect()
}

/// `drums` with `pitch` named `name`, or without its name when `name` is blank.
pub(crate) fn renamed(drums: &[DrumName], pitch: u8, name: &str) -> Vec<DrumName> {
    let mut map: Vec<DrumName> = drums.iter().filter(|d| d.pitch != pitch).cloned().collect();
    let name = name.trim();
    if !name.is_empty() {
        map.push(DrumName {
            pitch,
            name: name.into(),
        });
    }
    map
}

#[derive(Default)]
pub(crate) struct RowLabels {
    /// The pitch being named and the name as typed.
    naming: Option<(u8, String)>,
}

pub(crate) fn edit_cells(clip: &Clip, cells: &BTreeMap<(u32, u8), bool>) -> Vec<Command> {
    let mut existing = BTreeMap::new();
    for n in clip.notes.iter() {
        existing
            .entry((n.start / SIXTEENTH, n.pitch))
            .or_insert_with(Vec::new)
            .push(n.id);
    }
    let mut remove = Vec::new();
    let mut add = Vec::new();
    for (&(step, pitch), &on) in cells {
        let Some(start) = step.checked_mul(SIXTEENTH).filter(|s| *s < clip.len) else {
            continue;
        };
        match (on, existing.get(&(step, pitch))) {
            (false, Some(ids)) => remove.extend_from_slice(ids),
            (true, None) => add.push(NoteSpec {
                start,
                len: SIXTEENTH.min(clip.len - start),
                pitch,
                vel: None,
                prob: None,
                ratchet: None,
                cond: None,
            }),
            _ => {}
        }
    }
    let mut cmds = Vec::new();
    if !remove.is_empty() {
        cmds.push(Command::RemoveNotes {
            clip: clip.id,
            ids: remove,
        });
    }
    if !add.is_empty() {
        cmds.push(Command::AddNotes {
            clip: clip.id,
            notes: add,
        });
    }
    cmds
}

impl RowLabels {
    /// A row's label: the drum map's name for its pitch, else the note name.
    /// Its menu names the pitch.
    pub(crate) fn row_label(
        &mut self,
        ui: &mut Ui,
        track: &Track,
        pitch: u8,
        size: [f32; 2],
        handle: &Handle,
    ) {
        let note = format!("{} ({pitch})", note_name(pitch));
        let text = track
            .drum_name(pitch)
            .map_or_else(|| note_name(pitch), str::to_string);
        let label = ui
            .add_sized(
                size,
                egui::Label::new(text).truncate().sense(Sense::click()),
            )
            .on_hover_text(format!("{note}. Right-click to name it."));
        let id = format!("track.{}.drum.{pitch}", track.id.0);
        super::probe::identify(&label, &format!("{id}.row"));
        let set = |drums: Vec<DrumName>, label: &str| {
            handle.user(
                label,
                Command::SetDrumMap {
                    track: track.id,
                    drums,
                },
            );
        };
        // Typing a name clicks inside the menu: only a click outside closes it.
        let menu = egui::Popup::context_menu(&label)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let shown = menu.show(|ui| {
            // Another row's unfinished name is not this pitch's.
            if self.naming.as_ref().is_none_or(|(p, _)| *p != pitch) {
                let current = track.drum_name(pitch).unwrap_or_default().to_string();
                self.naming = Some((pitch, current));
            }
            let Some((_, name)) = self.naming.as_mut() else {
                return;
            };
            ui.label(format!("Name {note}"));
            let field = ui.add(
                egui::TextEdit::singleline(name)
                    .char_limit(DRUM_NAME_MAX)
                    .hint_text("Kick, Snare, Closed hat ..."),
            );
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            super::probe::identify(&field, &format!("{id}.text"));
            let apply = ui.button("Name");
            super::probe::identify(&apply, &format!("{id}.name"));
            if apply.clicked() || entered {
                set(renamed(&track.drums, pitch, name), "Name a drum");
                ui.close();
            }
            if track.drum_name(pitch).is_some() && {
                let remove = ui.button("Remove the name");
                super::probe::identify(&remove, &format!("{id}.remove"));
                remove.clicked()
            } {
                set(renamed(&track.drums, pitch, ""), "Name a drum");
                ui.close();
            }
            if track.drums.is_empty() && {
                let gm = ui.button("Use the General MIDI names");
                super::probe::identify(&gm, &format!("track.{}.drums.gm", track.id.0));
                gm.clicked()
            } {
                set(general_midi(), "Name the General MIDI drums");
                ui.close();
            }
        });
        // A menu that is gone forgets what was typed in it.
        if shown.is_none() && self.naming.as_ref().is_some_and(|(p, _)| *p == pitch) {
            self.naming = None;
        }
    }
}
