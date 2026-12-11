//! Musical time is shared by the three canvases and stays under the pointer while zooming.
use crate::ui::next::state::ZOOM;
use egui::{Pos2, Rect, Response, Ui};

#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub first: f64,
    pub span: f64,
}
impl Axis {
    pub fn new(first: f64, zoom: f32, bar: u32, len: u32) -> Self {
        let span = (f64::from(bar) / f64::from(zoom)).clamp(1.0, f64::from(len));
        Self {
            first: first.clamp(0.0, f64::from(len) - span),
            span,
        }
    }

    pub fn x(self, rect: Rect, tick: u32) -> f32 {
        rect.left() + ((f64::from(tick) - self.first) / self.span) as f32 * rect.width()
    }
    pub fn tick(self, rect: Rect, x: f32, len: u32) -> u32 {
        ((self.first + self.span * f64::from((x - rect.left()) / rect.width())) as u32).min(len - 1)
    }
    fn zoomed(self, anchor: f64, zoom: f32, bar: u32, len: u32) -> Self {
        let next = Self::new(self.first, zoom, bar, len);
        Self::new(
            self.first + (self.span - next.span) * anchor,
            zoom,
            bar,
            len,
        )
    }
}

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

    pub fn navigate(
        &mut self,
        canvas: &Response,
        rect: Rect,
        ctx: &super::ClipView<'_>,
        zoom: &mut f32,
        pitch: bool,
    ) -> Axis {
        let len = ctx.clip.len;
        let mut axis = Axis::new(self.first, *zoom, ctx.bar, len);
        if canvas.hovered()
            && let Some(p) = canvas.hover_pos()
        {
            let (factor, mut delta) = canvas
                .ctx
                .input(|i| (i.zoom_delta(), i.smooth_scroll_delta));
            if ctx.crowded {
                delta.y = 0.0;
            }
            if factor != 1.0 {
                *zoom = (*zoom * factor).clamp(*ZOOM.start(), *ZOOM.end());
                let anchor = f64::from(((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
                axis = axis.zoomed(anchor, *zoom, ctx.bar, len);
            }
            if pitch {
                self.pitch_scroll += delta.y / super::tokens::SPACE_LG;
                let rows = self.pitch_scroll.trunc();
                self.pitch_scroll -= rows;
                self.low = (i32::from(self.low) + rows as i32).clamp(0, 127) as u8;
            }
            let pan = if pitch { delta.x } else { delta.x + delta.y };
            axis = Axis::new(
                axis.first - f64::from(pan / rect.width()) * axis.span,
                *zoom,
                ctx.bar,
                len,
            );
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
        let a = Axis::new(1920.0, 1.0, 3840, 15360);
        let b = a.zoomed(0.25, 2.0, 3840, 15360);
        assert_eq!(a.first + a.span * 0.25, b.first + b.span * 0.25);
        assert_eq!(b.zoomed(1.0, 0.125, 3840, 15360).first, 0.0);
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
