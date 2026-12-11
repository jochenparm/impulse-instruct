use super::{
    ClipView, Viewport,
    time::{Rows, marked},
    tokens,
};
use crate::{
    model::SIXTEENTH,
    ui::step_grid::{self, edit_cells},
};
use egui::{PointerButton, Rect, Sense, Stroke, StrokeKind, Ui, pos2};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Steps {
    labels: step_grid::Steps,
    paint: BTreeMap<(u32, u8), bool>,
    brush: Option<bool>,
    previous: Option<(u32, u8)>,
}
impl Steps {
    pub fn cancel_gesture(&mut self) {
        self.brush = None;
        self.previous = None;
        self.paint.clear();
    }

    pub fn show(&mut self, ui: &mut Ui, ctx: &ClipView<'_>, view: &mut Viewport, zoom: &mut f32) {
        let clip = ctx.clip;
        let outer = ui.available_rect_before_wrap();
        let label_width = tokens::METER_LENGTH.min(outer.width() / 4.0);
        let area = Rect::from_min_max(pos2(outer.left() + label_width, outer.top()), outer.max);
        if !area.is_positive() {
            return;
        }
        let response = ui.interact(
            area,
            ui.make_persistent_id("steps.grid"),
            Sense::click_and_drag(),
        );
        let axis = view.navigate(&response, area, ctx, zoom, true);
        let rows = Rows::new(area, view.low);
        view.low = rows.low;
        let first = axis.first as u32 / SIXTEENTH;
        let end = ((axis.first + axis.span).ceil() as u32).div_ceil(SIXTEENTH);
        let on: BTreeSet<_> = clip
            .notes
            .iter()
            .map(|n| (n.start / SIXTEENTH, n.pitch))
            .collect();
        let upcoming = ctx.upcoming.map(|c| {
            c.notes
                .iter()
                .map(|n| (n.start / SIXTEENTH, n.pitch))
                .collect::<BTreeSet<_>>()
        });
        let cell = |pos: egui::Pos2| {
            (
                axis.tick(area, pos.x, clip.len) / SIXTEENTH,
                rows.pitch(pos),
            )
        };
        let (pressed, released, origin, current) = ui.input(|i| {
            (
                i.pointer.button_pressed(PointerButton::Primary),
                i.pointer.button_released(PointerButton::Primary),
                i.pointer.press_origin(),
                i.pointer.interact_pos(),
            )
        });
        if pressed
            && (response.is_pointer_button_down_on() || response.clicked())
            && let Some(p) = origin.filter(|p| area.contains(*p))
        {
            let at = cell(p);
            self.brush = Some(!on.contains(&at));
            self.previous = Some(at);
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
        let painter = ui.painter_at(area);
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
            for step in first..end {
                let left = axis.x(area, step * SIXTEENTH).max(area.left());
                let right = axis.x(area, (step + 1) * SIXTEENTH).min(area.right());
                let cell = Rect::from_min_max(pos2(left, row.top()), pos2(right, row.bottom()));
                if !cell.is_positive() {
                    continue;
                }
                let shape = cell.shrink(tokens::HAIRLINE.min(cell.width() / 4.0));
                let active = self
                    .paint
                    .get(&(step, pitch))
                    .copied()
                    .unwrap_or_else(|| on.contains(&(step, pitch)));
                let fill = if active {
                    ctx.color
                } else if (step / 4).is_multiple_of(2) {
                    tokens::CONTROL
                } else {
                    tokens::RAISED
                };
                painter.rect_filled(shape, tokens::RADIUS_MARKER, fill);
                if upcoming
                    .as_ref()
                    .is_some_and(|s| s.contains(&(step, pitch)) != on.contains(&(step, pitch)))
                {
                    painter.rect_stroke(
                        shape,
                        tokens::RADIUS_MARKER,
                        Stroke::new(tokens::STROKE_WIDTH, tokens::AGENT),
                        StrokeKind::Inside,
                    );
                }
                marked(
                    ui,
                    (step, pitch),
                    format_args!("clip.{}.step.{step}.{pitch}", clip.id.0),
                    || {
                        format!(
                            "{} step {}",
                            crate::command::digest::note_name(pitch),
                            step + 1
                        )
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
