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
                crate::model::Meter {
                    num: ctx.tempo.num,
                    den: ctx.tempo.den,
                    changes: &[],
                    start: 0,
                    cycle: None,
                },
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
        folded: Option<&[u8]>,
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
                if rows != 0.0 {
                    self.low = if let Some(pitches) = folded {
                        let index = pitches.partition_point(|p| *p < self.low) as i32;
                        pitches[(index + rows as i32).clamp(0, pitches.len() as i32 - 1) as usize]
                    } else {
                        (i32::from(self.low) + rows as i32).clamp(0, 127) as u8
                    };
                }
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

pub(super) struct Rows<'a> {
    folded: Option<&'a [u8]>,
    pub area: Rect,
    pub count: u8,
    pub low: u8,
}
impl<'a> Rows<'a> {
    pub fn new(area: Rect, low: u8) -> Self {
        Self::sized(area, low, super::tokens::SPACE_LG)
    }
    /// As many rows of about `row` points as fill the area.
    pub fn sized(area: Rect, low: u8, row: f32) -> Self {
        Self::for_pitches(area, low, row, None)
    }
    pub fn for_pitches(area: Rect, low: u8, row: f32, pitches: Option<&'a [u8]>) -> Self {
        let total = pitches.map_or(128, <[u8]>::len);
        let count = (area.height() / row).round().clamp(1.0, total as f32) as u8;
        let first = pitches
            .map_or(usize::from(low), |all| all.partition_point(|p| *p < low))
            .min(total - usize::from(count));
        let folded = pitches.map(|all| &all[first..first + usize::from(count)]);
        Self {
            area,
            low: folded.map_or(first as u8, |rows| rows[0]),
            count,
            folded,
        }
    }
    fn pitch_at(&self, row: u8) -> u8 {
        self.folded
            .map_or_else(|| self.low + row, |all| all[usize::from(row)])
    }
    pub fn pitch(&self, point: Pos2) -> u8 {
        let row =
            ((self.area.bottom() - point.y) / self.area.height() * f32::from(self.count)) as u8;
        self.pitch_at(row.min(self.count - 1))
    }
    /// Each visible pitch with its row, lowest first.
    pub fn iter(&self) -> impl Iterator<Item = (u8, Rect)> + '_ {
        (0..self.count).map(|row| (self.pitch_at(row), self.row_rect(row)))
    }
    pub fn rect(&self, pitch: u8) -> Option<Rect> {
        let row = match self.folded {
            Some(pitches) => pitches.binary_search(&pitch).ok()? as u8,
            None => pitch.checked_sub(self.low)?,
        };
        (row < self.count).then(|| self.row_rect(row))
    }
    fn row_rect(&self, row: u8) -> Rect {
        let height = self.area.height() / f32::from(self.count);
        let bottom = self.area.bottom() - f32::from(row) * height;
        Rect::from_min_max(
            egui::pos2(self.area.left(), bottom - height),
            egui::pos2(self.area.right(), bottom),
        )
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
    fn folded_rows_round_trip_every_scale_at_both_ends_of_the_keyboard() {
        let area = Rect::from_min_max(egui::pos2(24.0, 30.0), egui::pos2(400.0, 174.0));
        for &scale in crate::music::Scale::all() {
            for root in 0..12 {
                let pitches = crate::music::scale_notes(root, scale);
                for low in [0, 49, 126] {
                    let rows = Rows::for_pitches(area, low, 12.0, Some(&pitches));
                    let shown: Vec<_> = rows
                        .iter()
                        .map(|(pitch, rect)| {
                            assert_eq!(rows.pitch(rect.center()), pitch);
                            assert_eq!(rows.rect(pitch), Some(rect));
                            pitch
                        })
                        .collect();
                    assert!(pitches.windows(shown.len()).any(|window| window == shown));
                    for pitch in 0..128 {
                        assert_eq!(rows.rect(pitch).is_some(), shown.contains(&pitch));
                    }
                }
            }
        }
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
