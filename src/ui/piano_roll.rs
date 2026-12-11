//! Clip editor. The ruler, painted notes and pointer use the same tick/pitch mapping.
use std::ops::RangeInclusive;

use egui::{Align2, DragValue, FontId, Pos2, Rect, Sense, Stroke, Ui, pos2};

use crossbeam_channel::Receiver;

use crate::command::{Command, NoteSpec, Refusal, digest::note_name};
use crate::conductor::Done;
use crate::model::{Clip, ClipId, Cond, Note, PPQ, SIXTEENTH, Tempo};
use crate::ui::theme;

const ROWS: u8 = 24;
/// How near a note's right edge a drag changes its length instead of moving it, in points.
const EDGE: f32 = 5.0;

/// The grid choices in ticks. Off places, moves and sizes notes to the tick.
pub(crate) const GRIDS: [(&str, u32); 7] = [
    ("1/4", PPQ),
    ("1/8", PPQ / 2),
    ("1/8 triplet", PPQ / 3),
    ("1/16", SIXTEENTH),
    ("1/16 triplet", PPQ / 6),
    ("1/32", PPQ / 8),
    ("Off", 1),
];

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

/// What a drag does to the clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Gesture {
    /// From empty space: write a note.
    Draw,
    /// From a note: move that ID in one transaction.
    Move(Note),
    /// From a note's right edge: change its length.
    Resize(Note),
}

pub(crate) struct Drag {
    pub(crate) from: (u32, u8),
    pub(crate) gesture: Gesture,
    /// The snap in ticks; 1 is off the grid.
    pub(crate) grid: u32,
}

impl Drag {
    fn snap(&self, tick: u32) -> u32 {
        tick / self.grid * self.grid
    }

    /// Compute the same placement for the drag preview and its eventual command.
    fn placement(&self, clip_len: u32, to: (u32, u8)) -> (u32, u32, u8) {
        let a = self.snap(self.from.0);
        let b = self.snap(to.0);
        match self.gesture {
            Gesture::Move(note) => {
                let start = (i64::from(note.start) + i64::from(b) - i64::from(a))
                    .clamp(0, i64::from(clip_len - 1)) as u32;
                let pitch = (i32::from(note.pitch) + i32::from(to.1) - i32::from(self.from.1))
                    .clamp(0, 127) as u8;
                (start, note.len, pitch)
            }
            // The end covers the step under the pointer, and at least the step the note starts in.
            Gesture::Resize(note) => {
                let end = (b.max(self.snap(note.start)) + self.grid).min(clip_len);
                (note.start, end - note.start, note.pitch)
            }
            // Off the grid a drag spans exactly what it covered; a click writes a sixteenth.
            Gesture::Draw if self.grid == 1 => {
                let start = a.min(b);
                let len = if a == b { SIXTEENTH } else { a.max(b) - start };
                (start, len.min(clip_len - start), self.from.1)
            }
            Gesture::Draw => {
                let start = a.min(b);
                (
                    start,
                    (a.max(b) + self.grid).min(clip_len) - start,
                    self.from.1,
                )
            }
        }
    }

    pub(crate) fn edit(&self, clip: &Clip, to: (u32, u8)) -> Option<Command> {
        let (start, len, pitch) = self.placement(clip.len, to);
        match self.gesture {
            Gesture::Move(note) => {
                (start != note.start || pitch != note.pitch).then(|| Command::MoveNotes {
                    clip: clip.id,
                    ids: vec![note.id],
                    ticks: i64::from(start) - i64::from(note.start),
                    semitones: i32::from(pitch) - i32::from(note.pitch),
                })
            }
            Gesture::Resize(note) => (len != note.len).then(|| Command::EditNotes {
                clip: clip.id,
                ids: vec![note.id],
                len: Some(len),
                vel: None,
                prob: None,
                ratchet: None,
                cond: None,
            }),
            Gesture::Draw => Some(Command::AddNotes {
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
            }),
        }
    }
}

/// A control of the selected note.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Field {
    Len,
    Vel,
    Prob,
    Ratchet,
    Pass,
    Every,
}

/// The selected note's command for one control's new value.
pub(crate) fn note_edit(clip: ClipId, note: &Note, field: Field, value: f64) -> Command {
    let whole = value.round().clamp(0.0, f64::from(u32::MAX));
    let small = whole.min(255.0) as u8;
    let (mut len, mut vel, mut prob, mut ratchet, mut cond) = (None, None, None, None, None);
    match field {
        Field::Len => len = Some(whole as u32),
        Field::Vel => vel = Some(small),
        Field::Prob => prob = Some((value / 100.0).clamp(0.0, 1.0) as f32),
        Field::Ratchet => ratchet = Some(small),
        Field::Pass => {
            cond = Some(Cond {
                a: small,
                b: note.cond.b,
            })
        }
        // Fewer passes bring the chosen pass along.
        Field::Every => {
            cond = Some(Cond {
                a: note.cond.a.min(small),
                b: small,
            })
        }
    }
    Command::EditNotes {
        clip,
        ids: vec![note.id],
        len,
        vel,
        prob,
        ratchet,
        cond,
    }
}

/// One number of the selected note. A drag sends its value once, when it ends.
fn number(
    ui: &mut Ui,
    pending: &mut Option<(u32, Field, f64)>,
    (note, field): (u32, Field),
    value: f64,
    range: RangeInclusive<f64>,
    speed: f64,
) -> Option<f64> {
    let mine = |p: &(u32, Field, f64)| p.0 == note && p.1 == field;
    let mut shown = pending.filter(mine).map_or(value, |p| p.2);
    let edit = ui.add(
        DragValue::new(&mut shown)
            .range(range)
            .speed(speed)
            .fixed_decimals(0)
            .update_while_editing(false),
    );
    if edit.changed() {
        *pending = Some((note, field, shown));
    }
    if !edit.dragged() && pending.is_some_and(|p| mine(&p)) {
        let (_, _, v) = pending.take()?;
        return (v != value).then_some(v);
    }
    None
}

pub(crate) struct PianoRoll {
    clip: Option<ClipId>,
    bar: u32,
    lowest: u8,
    drag: Option<Drag>,
    /// The snap in ticks; 1 is off the grid.
    grid: u32,
    /// The note the controls edit, by its ID in the clip.
    selected: Option<u32>,
    /// A control being dragged: note ID, control and value.
    pending: Option<(u32, Field, f64)>,
    /// A drawn note's expected ID, selected once the conductor has taken it.
    drawn: Option<(u32, Receiver<Result<Done, Refusal>>)>,
}

impl Default for PianoRoll {
    fn default() -> Self {
        Self {
            clip: None,
            bar: 1,
            lowest: 48,
            drag: None,
            grid: SIXTEENTH,
            selected: None,
            pending: None,
            drawn: None,
        }
    }
}

impl PianoRoll {
    /// Select the note `id` that `reply`'s transaction writes, once it has landed.
    pub(crate) fn select_when_landed(&mut self, id: u32, reply: Receiver<Result<Done, Refusal>>) {
        self.drawn = Some((id, reply));
    }

    /// The selected note's controls; at most one of them sends a command per frame.
    fn note_controls(&mut self, ui: &mut Ui, clip: ClipId, note: &Note) -> Option<Command> {
        let id = note.id;
        let mut sent = None;
        let pending = &mut self.pending;
        ui.label(egui::RichText::new(note_name(note.pitch)).strong());
        ui.label("Length");
        let speed = (f64::from(self.grid) / 8.0).max(1.0);
        let len = f64::from(note.len);
        if let Some(v) = number(ui, pending, (id, Field::Len), len, 1.0..=1e6, speed) {
            sent = Some(note_edit(clip, note, Field::Len, v));
        }
        ui.label("ticks");
        ui.separator();
        ui.label("Velocity");
        let vel = f64::from(note.vel);
        if let Some(v) = number(ui, pending, (id, Field::Vel), vel, 1.0..=127.0, 0.5) {
            sent = Some(note_edit(clip, note, Field::Vel, v));
        }
        ui.separator();
        ui.label("Probability %");
        let prob = (f64::from(note.prob) * 100.0).round();
        if let Some(v) = number(ui, pending, (id, Field::Prob), prob, 0.0..=100.0, 0.5) {
            sent = Some(note_edit(clip, note, Field::Prob, v));
        }
        ui.separator();
        ui.label("Ratchet");
        let ratchet = f64::from(note.ratchet);
        if let Some(v) = number(ui, pending, (id, Field::Ratchet), ratchet, 1.0..=8.0, 0.05) {
            sent = Some(note_edit(clip, note, Field::Ratchet, v));
        }
        ui.separator();
        ui.label("Plays on pass")
            .on_hover_text("The note plays on this pass of every so many passes of the clip.");
        let (a, b) = (f64::from(note.cond.a), f64::from(note.cond.b));
        if let Some(v) = number(ui, pending, (id, Field::Pass), a, 1.0..=b, 0.05) {
            sent = Some(note_edit(clip, note, Field::Pass, v));
        }
        ui.label("of");
        if let Some(v) = number(ui, pending, (id, Field::Every), b, 1.0..=16.0, 0.05) {
            sent = Some(note_edit(clip, note, Field::Every, v));
        }
        sent
    }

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
            self.selected = None;
            self.pending = None;
            self.drawn = None;
        }
        if let Some((id, reply)) = &self.drawn
            && let Ok(outcome) = reply.try_recv()
        {
            if outcome.is_ok() {
                self.selected = Some(*id);
            }
            self.drawn = None;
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
            ui.separator();
            ui.label("Grid");
            let shown = GRIDS
                .iter()
                .find(|(_, ticks)| *ticks == self.grid)
                .map_or("1/16", |(name, _)| name);
            egui::ComboBox::from_id_salt("piano-roll-grid")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for (name, ticks) in GRIDS {
                        ui.selectable_value(&mut self.grid, ticks, name);
                    }
                });
        });
        let selected = self
            .selected
            .and_then(|id| clip.notes.iter().find(|n| n.id == id))
            .copied();
        let mut edited = None;
        if let Some(note) = &selected {
            ui.horizontal_wrapped(|ui| edited = self.note_controls(ui, clip.id, note));
        } else {
            self.pending = None;
        }
        let drawn = self.canvas(ui, clip, tempo, playhead);
        edited.or(drawn)
    }

    /// The keys, the grid, the notes and what the pointer does to them.
    fn canvas(
        &mut self,
        ui: &mut Ui,
        clip: &Clip,
        tempo: Tempo,
        playhead: Option<u32>,
    ) -> Option<Command> {
        let bar_ticks = tempo.bar_ticks();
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
        // Off the grid, sixteenths stay as a guide. Lines closer than a few points are left out.
        let step = if self.grid == 1 { SIXTEENTH } else { self.grid };
        if grid.x((first + step).min(grid.end)) - grid.x(first) >= 4.0 {
            let mut tick = first;
            while tick < grid.end {
                painter.vline(grid.x(tick), rect.y_range(), Stroke::new(0.7, theme::SLATE));
                tick += step;
            }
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
                super::probe::mark(ui, (clip.id, n.id), format_args!("Note {}", n.id), r);
                painter.rect_filled(r, 1.0, theme::note_color(n.pitch));
                // A note that may skip a pass is dimmed by its chance of being left out.
                if n.prob < 1.0 {
                    let alpha = ((1.0 - n.prob) * 160.0) as u8;
                    painter.rect_filled(r, 1.0, theme::rgba_unmultiplied(0, 0, 0, alpha));
                }
                let velocity = r.width() * f32::from(n.vel) / 127.0;
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(r.left(), r.bottom() - 2.0),
                        pos2(r.left() + velocity, r.bottom()),
                    ),
                    0.0,
                    theme::white_alpha(150),
                );
                let ratchet = u64::from(n.ratchet);
                for k in 1..ratchet {
                    let t = u64::from(n.start) + u64::from(n.len) * k / ratchet;
                    if let Ok(t) = u32::try_from(t)
                        && (first..grid.end).contains(&t)
                    {
                        painter.vline(
                            grid.x(t),
                            r.y_range().shrink(2.0),
                            Stroke::new(1.0, theme::VOID),
                        );
                    }
                }
                if self.selected == Some(n.id) {
                    painter.rect_stroke(
                        r,
                        1.0,
                        Stroke::new(1.5, theme::GHOST),
                        egui::StrokeKind::Inside,
                    );
                }
                if r.width() > 25.0 && row_height >= 11.0 {
                    let name = if n.cond == Cond::ALWAYS {
                        note_name(n.pitch)
                    } else {
                        format!("{} {}:{}", note_name(n.pitch), n.cond.a, n.cond.b)
                    };
                    painter.text(
                        r.left_center() + egui::vec2(3.0, 0.0),
                        Align2::LEFT_CENTER,
                        name,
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
        // On a note whose end is on this page, the last few points change its length.
        let on_edge = |n: &Note, p: Pos2| {
            n.start.saturating_add(n.len) <= grid.end
                && grid
                    .note_rect(n.start, n.len, n.pitch)
                    .is_some_and(|r| r.right() - p.x <= EDGE.min(r.width() / 3.0))
        };
        if let Some(p) = response.hover_pos()
            && self.drag.is_none()
            && hit(p).is_some_and(|n| on_edge(&n, p))
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let pointer = response.interact_pointer_pos();
        if response.drag_started_by(egui::PointerButton::Primary)
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
            && let Some(from) = grid.cell(p)
        {
            let gesture = match hit(p) {
                Some(n) if on_edge(&n, p) => Gesture::Resize(n),
                Some(n) => Gesture::Move(n),
                None => Gesture::Draw,
            };
            self.drag = Some(Drag {
                from,
                gesture,
                grid: self.grid,
            });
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
            // Opening the property row changes the canvas's position and widget ID.
            // Keep the original canvas until it has received the release.
            if let Gesture::Move(n) | Gesture::Resize(n) = drag.gesture {
                self.selected = Some(n.id);
            }
            return drag.edit(clip, grid.cell(pointer?)?);
        }
        if response.secondary_clicked() {
            let removed = hit(pointer?)?;
            if self.selected == Some(removed.id) {
                self.selected = None;
            }
            return Some(Command::RemoveNotes {
                clip: clip.id,
                ids: vec![removed.id],
            });
        }
        if response.clicked()
            && let Some(p) = pointer
        {
            if let Some(n) = hit(p) {
                self.selected = Some(n.id);
                return None;
            }
            let from = grid.cell(p)?;
            return Drag {
                from,
                gesture: Gesture::Draw,
                grid: self.grid,
            }
            .edit(clip, from);
        }
        response.on_hover_text(
            "Click to add a note or select one. Drag to draw, drag a note to move it, \
             or drag its right edge to change its length. Right-click a note to remove it.",
        );
        None
    }
}
