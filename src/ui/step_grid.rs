use std::collections::BTreeMap;

use egui::{DragValue, ScrollArea, Sense, Ui};

use super::{theme, widgets};
use crate::command::digest::note_name;
use crate::command::{At, Author, Command, DRUM_NAME_MAX, NoteSpec, Transaction};
use crate::conductor::Handle;
use crate::model::{Clip, ClipId, DrumName, SIXTEENTH, Track};

const COLS: usize = 16;
const ROWS: usize = 12;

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

pub(crate) struct Steps {
    page: u32,
    low: u8,
    clip: Option<ClipId>,
    paint: BTreeMap<(u32, u8), bool>,
    /// The pitch being named and the name as typed.
    naming: Option<(u8, String)>,
}

impl Default for Steps {
    fn default() -> Self {
        Self {
            page: 0,
            low: 48,
            clip: None,
            paint: BTreeMap::new(),
            naming: None,
        }
    }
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

impl Steps {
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

    pub fn show(
        &mut self,
        ui: &mut Ui,
        track: &Track,
        clip: &Clip,
        playhead: Option<u32>,
        handle: &Handle,
    ) {
        if self.clip != Some(clip.id) {
            self.clip = Some(clip.id);
            self.page = 0;
            self.paint.clear();
            if let Some(n) = clip.notes.first() {
                self.low = (n.pitch / 12 * 12).min(116);
            }
        }
        let steps = clip.len.div_ceil(SIXTEENTH);
        let pages = steps.div_ceil(COLS as u32).max(1);
        self.page = self.page.min(pages - 1);
        ui.horizontal_wrapped(|ui| {
            ui.label(&clip.name);
            let mut page = self.page + 1;
            ui.add(DragValue::new(&mut page).range(1..=pages).prefix("Page "));
            self.page = page - 1;
            ui.label(format!("/ {pages}"));
            ui.add(
                DragValue::new(&mut self.low)
                    .range(0..=116)
                    .prefix("Lowest key "),
            );
            ui.label(note_name(self.low));
        });
        let first = self.page * COLS as u32;
        let mut visible = [[None; COLS]; ROWS];
        for n in clip.notes.iter() {
            if let (Some(row), Some(col)) = (
                n.pitch.checked_sub(self.low),
                (n.start / SIXTEENTH).checked_sub(first),
            ) && usize::from(row) < ROWS
                && (col as usize) < COLS
            {
                visible[usize::from(row)][col as usize] = Some(n);
            }
        }
        // Drum names need a wider column than note names.
        let label_width = if track.drums.is_empty() { 40.0 } else { 110.0 };
        let size =
            ((ui.available_width() - label_width - 7.0) / COLS as f32 - 3.0).clamp(15.0, 40.0);
        ScrollArea::both().id_salt("step_grid").show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(3.0, 2.0);
            for row in (0..ROWS).rev() {
                let pitch = self.low + row as u8;
                let pitch_name = note_name(pitch);
                ui.horizontal(|ui| {
                    self.row_label(ui, track, pitch, [label_width, size], handle);
                    for (col, &note) in visible[row].iter().enumerate() {
                        let step = first + col as u32;
                        if step >= steps {
                            break;
                        }
                        let active = self
                            .paint
                            .get(&(step, pitch))
                            .copied()
                            .unwrap_or(note.is_some());
                        let here = playhead.is_some_and(|p| p / SIXTEENTH == step);
                        let selected = widgets::step_button(
                            ui,
                            format_args!("{pitch_name} step {}", step + 1),
                            active,
                            here,
                            note.map_or(1.0, |n| f32::from(n.vel) / 127.0),
                            note.map_or(1.0, |n| n.prob),
                            0,
                            Some(theme::note_color(pitch)),
                            None,
                            size,
                        );
                        if let Some(on) = selected {
                            self.paint.insert((step, pitch), on);
                        }
                    }
                });
            }
        });
        if !self.paint.is_empty() && !ui.input(|i| i.pointer.primary_down()) {
            let cmds = edit_cells(clip, &std::mem::take(&mut self.paint));
            if !cmds.is_empty() {
                handle.send(Transaction {
                    author: Author::User,
                    label: "Edit step grid".into(),
                    at: At::Now,
                    cmds,
                });
            }
        }
    }
}
