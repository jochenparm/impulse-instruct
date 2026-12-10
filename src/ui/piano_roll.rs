//! Clip editor. The ruler, painted notes and pointer use the same tick/pitch mapping.
use egui::{Align2, FontId, Pos2, Rect, Sense, Stroke, Ui, pos2};

use crate::command::{Command, NoteSpec, digest::note_name};
use crate::model::{Clip, ClipId, Note, PPQ, SIXTEENTH, Tempo};
use crate::ui::theme;

const ROWS: u8 = 24;

/// One visible page. Both time and pitch use half-open ranges.
pub(crate) struct Grid {
    pub rect: Rect,
    pub first: u32,
    pub end: u32,
    pub lowest: u8,
}

impl Grid {
    pub(crate) fn x(&self, tick: u32) -> f32 {
        self.rect.left()
            + self.rect.width() * (tick - self.first) as f32 / (self.end - self.first) as f32
    }

    pub(crate) fn cell(&self, p: Pos2) -> Option<(u32, u8)> {
        if !self.rect.is_positive()
            || !self.rect.contains(p)
            || p.x >= self.rect.right()
            || p.y >= self.rect.bottom()
        {
            return None;
        }
        let fraction = (p - self.rect.min) / self.rect.size();
        let tick = self.first + (fraction.x * (self.end - self.first) as f32) as u32;
        let row = ((fraction.y * f32::from(ROWS)) as u8).min(ROWS - 1);
        Some((tick.min(self.end - 1), self.lowest + (ROWS - 1 - row)))
    }

    pub(crate) fn note_rect(&self, start: u32, len: u32, pitch: u8) -> Option<Rect> {
        let end = start.saturating_add(len).min(self.end);
        let start = start.max(self.first);
        let row = pitch.checked_sub(self.lowest)?;
        if start >= end || row >= ROWS {
            return None;
        }
        let h = self.rect.height() / f32::from(ROWS);
        let top = self.rect.top() + f32::from(ROWS - 1 - row) * h;
        Some(Rect::from_min_max(
            pos2(self.x(start), top),
            pos2(self.x(end), top + h),
        ))
    }
}

/// A drag from empty space writes a note. Starting on a note moves that ID in one transaction.
pub(crate) struct Drag {
    pub(crate) from: (u32, u8),
    pub(crate) note: Option<Note>,
}

impl Drag {
    /// Compute the same placement for the drag preview and its eventual command.
    fn placement(&self, clip_len: u32, to: (u32, u8)) -> (u32, u32, u8) {
        let snap = |tick| tick / SIXTEENTH * SIXTEENTH;
        let a = snap(self.from.0);
        let b = snap(to.0);
        if let Some(note) = self.note {
            let start = (i64::from(note.start) + i64::from(b) - i64::from(a))
                .clamp(0, i64::from(clip_len - 1)) as u32;
            let pitch = (i32::from(note.pitch) + i32::from(to.1) - i32::from(self.from.1))
                .clamp(0, 127) as u8;
            (start, note.len, pitch)
        } else {
            let start = a.min(b);
            (
                start,
                (a.max(b) + SIXTEENTH).min(clip_len) - start,
                self.from.1,
            )
        }
    }

    pub(crate) fn edit(&self, clip: &Clip, to: (u32, u8)) -> Option<Command> {
        let (start, len, pitch) = self.placement(clip.len, to);
        if let Some(note) = self.note {
            return (start != note.start || pitch != note.pitch).then(|| Command::MoveNotes {
                clip: clip.id,
                ids: vec![note.id],
                ticks: i64::from(start) - i64::from(note.start),
                semitones: i32::from(pitch) - i32::from(note.pitch),
            });
        }
        Some(Command::AddNotes {
            clip: clip.id,
            notes: vec![NoteSpec {
                start,
                len,
                pitch,
                vel: None,
                prob: None,
                ratchet: None,
                cond: None,
            }],
        })
    }
}

#[derive(Default)]
pub(crate) struct PianoRoll {
    clip: Option<ClipId>,
    bar: u32,
    lowest: u8,
    drag: Option<Drag>,
}

impl PianoRoll {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        clip: &Clip,
        tempo: Tempo,
        playhead: Option<u32>,
    ) -> Option<Command> {
        if self.clip != Some(clip.id) {
            self.clip = Some(clip.id);
            self.lowest = clip
                .notes
                .first()
                .map_or(48, |n| n.pitch.saturating_sub(8))
                .min(128 - ROWS);
            self.bar = 1;
            self.drag = None;
        }
        let bar_ticks = tempo.bar_ticks();
        let bars = clip.len.div_ceil(bar_ticks).max(1);
        self.bar = self.bar.clamp(1, bars);
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(&clip.name).strong());
            ui.label("Bar");
            ui.add(egui::DragValue::new(&mut self.bar).range(1..=bars));
            ui.label(format!("/ {bars}"));
            ui.separator();
            ui.label("Lowest key");
            ui.add(egui::DragValue::new(&mut self.lowest).range(0..=128 - ROWS));
            ui.label(note_name(self.lowest));
        });
        let (outer, response) = ui.allocate_exact_size(
            ui.available_size().max(egui::Vec2::ZERO),
            Sense::click_and_drag(),
        );
        let rect = Rect::from_min_max(outer.min + egui::vec2(34.0, 18.0), outer.max);
        if !rect.is_positive() || clip.len == 0 {
            return None;
        }
        let first = (self.bar - 1) * bar_ticks;
        let grid = Grid {
            rect,
            first,
            end: (first + bar_ticks).min(clip.len),
            lowest: self.lowest,
        };
        let painter = ui.painter_at(outer);
        let row_height = rect.height() / f32::from(ROWS);
        let label = FontId::monospace(10.0);
        for row in 0..ROWS {
            let pitch = self.lowest + (ROWS - 1 - row);
            let top = rect.top() + f32::from(row) * row_height;
            let black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(outer.left(), top),
                    pos2(rect.left() - 2.0, top + row_height),
                ),
                0.0,
                if black { theme::SLATE } else { theme::FOG },
            );
            if pitch.is_multiple_of(12) {
                painter.text(
                    pos2(rect.left() - 5.0, top + row_height / 2.0),
                    Align2::RIGHT_CENTER,
                    note_name(pitch),
                    label.clone(),
                    theme::VOID,
                );
            }
            painter.rect_filled(
                Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), top + row_height)),
                0.0,
                if black { theme::DEEP } else { theme::PIT },
            );
            painter.hline(rect.x_range(), top, Stroke::new(0.5, theme::SLATE));
        }
        let beat = 4 * PPQ / u32::from(tempo.den);
        let mut tick = first;
        while tick < grid.end {
            painter.vline(grid.x(tick), rect.y_range(), Stroke::new(0.7, theme::SLATE));
            tick += SIXTEENTH;
        }
        for i in 0..u32::from(tempo.num) {
            let tick = first + i * beat;
            if tick >= grid.end {
                break;
            }
            let x = grid.x(tick);
            painter.vline(x, rect.y_range(), Stroke::new(1.0, theme::ASH));
            if i == 0 || grid.x((tick + beat).min(grid.end)) - x >= 18.0 {
                painter.text(
                    pos2(x + 2.0, outer.top()),
                    Align2::LEFT_TOP,
                    format!("{}", i + 1),
                    label.clone(),
                    theme::FOG,
                );
            }
        }
        for n in clip.notes.iter() {
            if let Some(r) = grid.note_rect(n.start, n.len, n.pitch) {
                painter.rect_filled(r, 1.0, theme::note_color(n.pitch));
                if r.width() > 25.0 && row_height >= 11.0 {
                    painter.text(
                        r.left_center() + egui::vec2(3.0, 0.0),
                        Align2::LEFT_CENTER,
                        note_name(n.pitch),
                        label.clone(),
                        theme::GHOST,
                    );
                }
            }
        }
        if let Some(tick) = playhead.filter(|t| (first..grid.end).contains(t)) {
            painter.vline(grid.x(tick), rect.y_range(), Stroke::new(1.2, theme::CHALK));
        }

        let hit = |p| {
            clip.notes
                .iter()
                .rev()
                .find(|n| {
                    grid.note_rect(n.start, n.len, n.pitch)
                        .is_some_and(|r| r.contains(p))
                })
                .copied()
        };
        let pointer = response.interact_pointer_pos();
        if response.drag_started_by(egui::PointerButton::Primary)
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
            && let Some(from) = grid.cell(p)
        {
            self.drag = Some(Drag { from, note: hit(p) });
        }
        if let (Some(drag), Some(to)) = (&self.drag, pointer.and_then(|p| grid.cell(p))) {
            let (start, len, pitch) = drag.placement(clip.len, to);
            if let Some(r) = grid.note_rect(start, len, pitch) {
                painter.rect_stroke(
                    r,
                    1.0,
                    Stroke::new(1.5, theme::CHALK),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            let drag = self.drag.take()?;
            return drag.edit(clip, grid.cell(pointer?)?);
        }
        if response.secondary_clicked() {
            return hit(pointer?).map(|n| Command::RemoveNotes {
                clip: clip.id,
                ids: vec![n.id],
            });
        }
        if response.clicked()
            && let Some(p) = pointer
            && hit(p).is_none()
        {
            let from = grid.cell(p)?;
            return Drag { from, note: None }.edit(clip, from);
        }
        response.on_hover_text(
            "Click to add. Drag to draw or move a note. Right-click a note to remove it.",
        );
        None
    }
}
