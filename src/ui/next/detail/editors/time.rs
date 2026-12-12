//! Editor navigation and accessibility for painted notes, cells and points.
use crate::ui::next::time_axis::{self, Axis, Scale};
use egui::{Pos2, Rect, Response, Ui};

pub(super) struct Viewport {
    pub first: f64,
    pub low: u8,
    pitch_scroll: f32,
}
impl Viewport {
    pub fn new(low: u8) -> Self {
        Self {
            first: 0.0,
            low,
            pitch_scroll: 0.0,
        }
    }

    pub fn ruler(
        &mut self,
        ui: &mut Ui,
        ctx: &super::ClipView<'_>,
        zoom: &mut f32,
        left: f32,
        right: f32,
    ) {
        let (mut row, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), super::tokens::SPACE_XL),
            egui::Sense::hover(),
        );
        row.min.x += left;
        row.max.x -= right;
        if row.is_positive() {
            let scale = Scale::clip(ctx.bar, ctx.clip.len);
            let axis = scale.axis(self.first, *zoom, row);
            self.first = time_axis::ruler(
                ui,
                &ctx.id("view.ruler"),
                axis,
                scale,
                zoom,
                ctx.tempo,
                if ctx.crowded {
                    time_axis::Wheel::ScrollingEditor
                } else {
                    time_axis::Wheel::Editor
                },
            )
            .0
            .first;
        }
    }

    pub fn navigate(
        &mut self,
        canvas: &Response,
        rect: Rect,
        ctx: &super::ClipView<'_>,
        zoom: &mut f32,
        pitch: bool,
    ) -> Axis {
        let len = ctx.clip.len;
        let scale = Scale::clip(ctx.bar, len);
        let mut axis = scale.axis(self.first, *zoom, rect);
        if canvas.hovered()
            && let Some(p) = canvas.hover_pos()
        {
            let (factor, mut delta) = canvas
                .ctx
                .input(|i| (i.zoom_delta(), i.smooth_scroll_delta));
            if ctx.crowded {
                delta.y = 0.0;
            }
            if pitch {
                self.pitch_scroll += delta.y / super::tokens::SPACE_LG;
                let rows = self.pitch_scroll.trunc();
                self.pitch_scroll -= rows;
                self.low = (i32::from(self.low) + rows as i32).clamp(0, 127) as u8;
            }
            let pan = if pitch { delta.x } else { delta.x + delta.y };
            axis = scale.navigate(axis, p.x, zoom, factor, pan);
        }
        self.first = axis.first;
        axis
    }
}

/// Painted controls share the canvas input handler. Format their accessibility metadata
/// only when a tree was requested; a zoomed-out drum page can contain thousands of cells.
pub(super) fn marked(
    ui: &Ui,
    salt: impl egui::AsIdSalt,
    id: impl std::fmt::Display,
    label: impl FnOnce() -> String,
    rect: Rect,
    selected: Option<bool>,
) {
    described(ui, salt, id, label, rect, |node| {
        node.set_role(egui::accesskit::Role::Button);
        if let Some(selected) = selected {
            node.set_toggled(if selected {
                egui::accesskit::Toggled::True
            } else {
                egui::accesskit::Toggled::False
            });
        }
    });
}

pub(super) fn described(
    ui: &Ui,
    salt: impl egui::AsIdSalt,
    id: impl std::fmt::Display,
    label: impl FnOnce() -> String,
    rect: Rect,
    semantics: impl FnOnce(&mut egui::accesskit::Node),
) {
    let rect = rect.intersect(ui.clip_rect());
    if !ui.is_visible() || !rect.is_positive() {
        return;
    }
    ui.ctx()
        .accesskit_node_builder(ui.make_persistent_id(salt), |node| {
            node.set_author_id(id.to_string());
            node.set_label(label());
            semantics(node);
            node.set_bounds(egui::accesskit::Rect {
                x0: rect.left().into(),
                y0: rect.top().into(),
                x1: rect.right().into(),
                y1: rect.bottom().into(),
            });
        });
}

/// A short click can finish between two UI passes, clearing pointer.press_origin.
pub(super) fn primary_press(response: &Response) -> Option<Pos2> {
    if !response.is_pointer_button_down_on() && !response.clicked_by(egui::PointerButton::Primary) {
        return None;
    }
    response.ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                ..
            } => Some(*pos),
            _ => None,
        })
    })
}

pub(super) struct Rows {
    pub area: Rect,
    pub count: u8,
    pub low: u8,
}
impl Rows {
    pub fn new(area: Rect, low: u8) -> Self {
        Self::sized(area, low, super::tokens::SPACE_LG)
    }
    /// As many rows of about `row` points as fill the area.
    pub fn sized(area: Rect, low: u8, row: f32) -> Self {
        let count = (area.height() / row).round().clamp(1.0, 128.0) as u8;
        Self {
            area,
            count,
            low: low.min(128 - count),
        }
    }
    pub fn pitch(&self, point: Pos2) -> u8 {
        self.low
            + (((self.area.bottom() - point.y) / self.area.height() * f32::from(self.count)) as u8)
                .min(self.count - 1)
    }
    /// Each visible pitch with its row, lowest first.
    pub fn iter(&self) -> impl Iterator<Item = (u8, Rect)> + '_ {
        (self.low..=self.low + self.count - 1).filter_map(|p| Some((p, self.rect(p)?)))
    }
    pub fn rect(&self, pitch: u8) -> Option<Rect> {
        let row = pitch.checked_sub(self.low)?;
        if row >= self.count {
            return None;
        }
        let height = self.area.height() / f32::from(self.count);
        let bottom = self.area.bottom() - f32::from(row) * height;
        Some(Rect::from_min_max(
            egui::pos2(self.area.left(), bottom - height),
            egui::pos2(self.area.right(), bottom),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zoom_anchors_the_pointer_and_stops_at_clip_bounds() {
        let scale = Scale::clip(3840, 15360);
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 30.0));
        let a = scale.axis(1920.0, 1.0, rect);
        let b = scale.zoom_at(a, 25.0, 2.0);
        assert_eq!(a.first + a.span * 0.25, b.first + b.span * 0.25);
        assert_eq!(scale.zoom_at(b, 100.0, 0.125).first, 0.0);
    }
    #[test]
    fn row_centres_round_trip_at_the_top_of_the_midi_range() {
        let area = Rect::from_min_max(egui::pos2(24.0, 30.0), egui::pos2(400.0, 174.0));
        let rows = Rows::new(area, 127);
        for p in rows.low..=127 {
            assert_eq!(rows.pitch(rows.rect(p).unwrap().center()), p);
        }
    }
}
