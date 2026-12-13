use super::{
    ClipView, Viewport,
    roll::shade,
    time::{Rows, marked, primary_press},
    tokens,
};
use crate::{
    model::{Note, SIXTEENTH},
    ui::step_grid::{self, edit_cells},
};
use egui::{PointerButton, Rect, Sense, Stroke, StrokeKind, Ui, pos2};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Steps {
    labels: step_grid::RowLabels,
    paint: BTreeMap<(u32, u8), bool>,
    brush: Option<bool>,
    selection_origin: Option<egui::Pos2>,
    previous: Option<(u32, u8)>,
}
impl Steps {
    pub fn cancel_gesture(&mut self) {
        self.selection_origin = None;
        self.brush = None;
        self.previous = None;
        self.paint.clear();
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        ctx: &ClipView<'_>,
        view: &mut Viewport,
        zoom: &mut f32,
        selection: &mut super::EditSelection,
    ) {
        let clip = ctx.clip;
        selection.retain_clip_items(clip);
        let label_width = tokens::METER_LENGTH.min(ui.available_width() / 4.0);
        view.ruler(ui, ctx, zoom, label_width, 0.0);
        let outer = ui.available_rect_before_wrap();
        let area = Rect::from_min_max(pos2(outer.left() + label_width, outer.top()), outer.max);
        if !area.is_positive() {
            return;
        }
        let response = ui.interact(
            area,
            ui.make_persistent_id("steps.grid"),
            Sense::click_and_drag(),
        );
        let axis = view.navigate(&response, area, ctx, zoom, true, None);
        let rows = Rows::new(area, view.low);
        view.low = rows.low;
        let first = axis.first as u32 / SIXTEENTH;
        let end = ((axis.first + axis.span).ceil() as u32).div_ceil(SIXTEENTH);
        let on = notes_by_step(&clip.notes);
        let upcoming = ctx.upcoming.map(|c| {
            c.notes
                .iter()
                .map(|n| (n.start / SIXTEENTH, n.pitch))
                .collect::<BTreeSet<_>>()
        });
        let cell = |pos: egui::Pos2| (axis.tick(pos.x, clip.len) / SIXTEENTH, rows.pitch(pos));
        let (released, current) = ui.input(|i| {
            (
                i.pointer.button_released(PointerButton::Primary),
                i.pointer.interact_pos(),
            )
        });
        if let Some(p) = primary_press(&response).filter(|p| area.contains(*p)) {
            let at = cell(p);
            if ui.input(|i| i.modifiers.shift) {
                self.selection_origin = Some(p);
            } else {
                self.brush = Some(!on.contains_key(&at));
                self.previous = Some(at);
            }
        }
        if let (Some(brush), Some(p), Some(prev)) = (self.brush, current, self.previous) {
            let at = cell(area.clamp(p));
            // A fast horizontal stroke may cross several columns between frames.
            if prev.1 == at.1 {
                for step in prev.0.min(at.0)..=prev.0.max(at.0) {
                    self.paint.insert((step, at.1), brush);
                }
            } else {
                self.paint.insert(at, brush);
            }
            self.previous = Some(at);
        }
        let ground: Vec<_> = (first..end)
            .map(|step| {
                if ctx
                    .meter
                    .beat_in_bar(u64::from(step * SIXTEENTH))
                    .is_multiple_of(2)
                {
                    tokens::CONTROL
                } else {
                    tokens::RAISED
                }
            })
            .collect();
        let painter = ui.painter_at(area);
        let mut ids = selection.note_ids(clip.id);
        if let Some((from, to)) = self.selection_origin.zip(current) {
            let bounds = Rect::from_two_pos(from, area.clamp(to));
            painter.rect_stroke(
                bounds,
                tokens::RADIUS_MARKER,
                Stroke::new(tokens::HAIRLINE, tokens::TEXT),
                StrokeKind::Inside,
            );
            if released {
                let (s1, p1) = cell(from);
                let (s2, p2) = cell(area.clamp(to));
                if s1 == s2 && p1 == p2 {
                    if let Some(n) = on.get(&(s1, p1))
                        && !ids.remove(&n.id)
                    {
                        ids.insert(n.id);
                    }
                } else {
                    ids.extend(
                        clip.notes
                            .iter()
                            .filter(|n| {
                                (s1.min(s2)..=s1.max(s2)).contains(&(n.start / SIXTEENTH))
                                    && (p1.min(p2)..=p1.max(p2)).contains(&n.pitch)
                            })
                            .map(|n| n.id),
                    );
                }
                selection.notes(ctx.track.id, clip.id, s1.min(s2) * SIXTEENTH, ids.clone());
            }
        }
        for pitch in rows.low..=rows.low + rows.count - 1 {
            let row = rows.rect(pitch).unwrap();
            let label = Rect::from_min_max(
                pos2(outer.left(), row.top()),
                pos2(area.left(), row.bottom()),
            );
            let mut labels = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("drum", pitch))
                    .max_rect(label),
            );
            self.labels.row_label(
                &mut labels,
                ctx.track,
                pitch,
                [label.width(), label.height()],
                ctx.handle,
            );
            for (step, &ground) in (first..end).zip(&ground) {
                let left = axis.x(step * SIXTEENTH).max(area.left());
                let right = axis.x((step + 1) * SIXTEENTH).min(area.right());
                let cell = Rect::from_min_max(pos2(left, row.top()), pos2(right, row.bottom()));
                if !cell.is_positive() {
                    continue;
                }
                let shape = cell.shrink(tokens::HAIRLINE.min(cell.width() / 4.0));
                let note = on.get(&(step, pitch));
                let active = self
                    .paint
                    .get(&(step, pitch))
                    .copied()
                    .unwrap_or(note.is_some());
                painter.rect_filled(shape, tokens::RADIUS_MARKER, ground);
                if active {
                    // Velocity is brightness; the chance to play fills the step from below.
                    let (fill, prob) =
                        note.map_or((ctx.color, 1.0), |n| (shade(ctx.color, n.vel), n.prob));
                    let level = shape.with_min_y(shape.bottom() - shape.height() * prob);
                    painter.rect_filled(level, tokens::RADIUS_MARKER, fill);
                    painter.rect_stroke(
                        shape,
                        tokens::RADIUS_MARKER,
                        Stroke::new(tokens::HAIRLINE, fill),
                        StrokeKind::Inside,
                    );
                }
                if note.is_some_and(|n| ids.contains(&n.id)) {
                    painter.rect_stroke(
                        shape,
                        tokens::RADIUS_MARKER,
                        Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
                        StrokeKind::Inside,
                    );
                }
                if upcoming
                    .as_ref()
                    .is_some_and(|s| s.contains(&(step, pitch)) != on.contains_key(&(step, pitch)))
                {
                    painter.rect_stroke(
                        shape,
                        tokens::RADIUS_MARKER,
                        Stroke::new(tokens::STROKE_WIDTH, ctx.preview_color()),
                        StrokeKind::Inside,
                    );
                }
                marked(
                    ui,
                    (step, pitch),
                    format_args!("clip.{}.step.{step}.{pitch}", clip.id.0),
                    || {
                        let name = crate::command::digest::note_name(pitch);
                        match note {
                            Some(n) => format!(
                                "{name} step {}, velocity {}, chance {:.0} %",
                                step + 1,
                                n.vel,
                                n.prob * 100.0
                            ),
                            None => format!("{name} step {}", step + 1),
                        }
                    },
                    cell,
                    Some(active),
                );
            }
        }
        ctx.playhead(ui, area, axis);
        if released {
            ctx.send("Paint steps", edit_cells(clip, &self.paint));
            self.cancel_gesture();
        } else if !ui.input(|i| i.pointer.primary_down()) {
            self.cancel_gesture();
        }
        ui.advance_cursor_after_rect(outer);
    }
}

/// The first note starting in each sixteenth, by step and pitch.
fn notes_by_step(notes: &[Note]) -> BTreeMap<(u32, u8), &Note> {
    let mut steps = BTreeMap::new();
    for n in notes {
        steps.entry((n.start / SIXTEENTH, n.pitch)).or_insert(n);
    }
    steps
}
