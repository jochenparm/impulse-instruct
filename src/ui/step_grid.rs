use std::collections::BTreeMap;

use egui::{DragValue, ScrollArea, Ui};

use super::{theme, widgets};
use crate::command::digest::note_name;
use crate::command::{At, Author, Command, NoteSpec, Transaction};
use crate::conductor::Handle;
use crate::model::{Clip, ClipId, SIXTEENTH};

const COLS: usize = 16;
const ROWS: usize = 12;

pub(crate) struct Steps {
    page: u32,
    low: u8,
    clip: Option<ClipId>,
    paint: BTreeMap<(u32, u8), bool>,
}

impl Default for Steps {
    fn default() -> Self {
        Self {
            page: 0,
            low: 48,
            clip: None,
            paint: BTreeMap::new(),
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
    pub fn show(&mut self, ui: &mut Ui, clip: &Clip, playhead: Option<u32>, handle: &Handle) {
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
        let size = ((ui.available_width() - 47.0) / COLS as f32 - 3.0).clamp(15.0, 40.0);
        ScrollArea::both().id_salt("step_grid").show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(3.0, 2.0);
            for row in (0..ROWS).rev() {
                let pitch = self.low + row as u8;
                ui.horizontal(|ui| {
                    ui.add_sized([40.0, size], egui::Label::new(note_name(pitch)));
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
