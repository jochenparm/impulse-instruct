//! Musical time is shared by the three canvases and stays under the pointer while zooming.
use crate::ui::next::{clip_meter::ClipMeter, state::ZOOM};
use egui::{Pos2, Rect, Response, Ui};

#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub first: f64,
    pub span: f64,
}
impl Axis {
    pub fn new(first: f64, zoom: f32, meter: ClipMeter<'_>, len: u32) -> Self {
        let bars = 1.0 / f64::from(zoom);
        let last = meter.bars_at_tick(f64::from(len));
        let latest = meter
            .tick_at_bars((last - bars).max(0.0))
            .min(f64::from(len - 1));
        let first = first.clamp(0.0, latest);
        let end = meter
            .tick_at_bars(meter.bars_at_tick(first) + bars)
            .min(f64::from(len));
        Self {
            first,
            span: (end - first).max(1.0),
        }
    }

    pub fn x(self, rect: Rect, tick: u32) -> f32 {
        rect.left() + ((f64::from(tick) - self.first) / self.span) as f32 * rect.width()
    }
    pub fn tick(self, rect: Rect, x: f32, len: u32) -> u32 {
        ((self.first + self.span * f64::from((x - rect.left()) / rect.width())) as u32).min(len - 1)
    }
    fn zoomed(self, anchor: f64, zoom: f32, meter: ClipMeter<'_>, len: u32) -> Self {
        let axis = |first| Self::new(first, zoom, meter, len);
        let under_pointer = |a: Self| a.first + anchor * a.span;
        let target = under_pointer(self);
        let mut next = axis(self.first + anchor * (self.span - axis(self.first).span));
        // Crossing a change makes the new span depend on where the viewport starts.
        // The tick under the pointer increases monotonically with the viewport origin.
        let (mut lo, mut hi) = (0.0, axis(f64::from(len)).first);
        for _ in 0..40 {
            let at = under_pointer(next);
            if (at - target).abs() < 1e-6
                || (at < target && next.first == hi)
                || (at > target && next.first == lo)
            {
                break;
            }
            if at < target {
                lo = next.first;
            } else {
                hi = next.first;
            }
            next = axis((lo + hi) / 2.0);
        }
        next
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
        folded: Option<&[u8]>,
    ) -> Axis {
        let len = ctx.clip.len;
        let mut axis = Axis::new(self.first, *zoom, ctx.meter, len);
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
                axis = axis.zoomed(anchor, *zoom, ctx.meter, len);
            }
            if pitch {
                self.scroll_pitch(delta.y / super::tokens::SPACE_LG, folded);
            }
            let pan = if pitch { delta.x } else { delta.x + delta.y };
            axis = Axis::new(
                axis.first - f64::from(pan / rect.width()) * axis.span,
                *zoom,
                ctx.meter,
                len,
            );
        }
        self.first = axis.first;
        axis
    }

    /// Show higher pitches for positive `rows`; fractions add up across calls.
    pub fn scroll_pitch(&mut self, rows: f32, folded: Option<&[u8]>) {
        self.pitch_scroll += rows;
        let whole = self.pitch_scroll.trunc();
        self.pitch_scroll -= whole;
        if whole != 0.0 {
            self.low = scrolled(self.low, whole as i32, folded);
        }
    }
}

/// The lowest row after moving `rows` rows, within MIDI or the folded scale.
fn scrolled(low: u8, rows: i32, folded: Option<&[u8]>) -> u8 {
    match folded {
        Some(pitches) => {
            let index = pitches.partition_point(|p| *p < low) as i32;
            pitches[(index + rows).clamp(0, pitches.len() as i32 - 1) as usize]
        }
        None => (i32::from(low) + rows).clamp(0, 127) as u8,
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
    pub fn row_height(&self) -> f32 {
        self.area.height() / f32::from(self.count)
    }
    pub fn rect(&self, pitch: u8) -> Option<Rect> {
        let row = match self.folded {
            Some(pitches) => pitches.binary_search(&pitch).ok()? as u8,
            None => pitch.checked_sub(self.low)?,
        };
        (row < self.count).then(|| self.row_rect(row))
    }
    fn row_rect(&self, row: u8) -> Rect {
        let height = self.row_height();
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
        let meter = super::super::tests::changing_meter(0);
        let a = Axis::new(1920.0, 1.0, meter, 15360);
        let b = a.zoomed(0.25, 2.0, meter, 15360);
        assert_eq!(a.span, 2640.0); // half of the 4/4 bar and half of the 3/8 bar
        assert!((a.first + a.span * 0.25 - b.first - b.span * 0.25).abs() < 1e-5);
        assert_eq!(Axis::new(3840.0, 1.0, meter, 15360).span, 1440.0);
        assert_eq!(b.zoomed(1.0, 0.125, meter, 15360).first, 0.0);
        let last_tick = super::super::tests::changing_meter(3839);
        assert_eq!(Axis::new(0.0, 16.0, last_tick, 15360).span, 1.0);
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
    fn scrolling_row_by_row_reaches_both_ends_of_midi_and_stops_there() {
        // Twelve rows of twelve points.
        let area = Rect::from_min_max(egui::pos2(24.0, 30.0), egui::pos2(400.0, 174.0));
        let mut view = Viewport::new(0);
        let mut lows = Vec::new();
        for _ in 0..200 {
            let rows = Rows::sized(area, view.low, 12.0);
            view.low = rows.low;
            for (pitch, rect) in rows.iter() {
                assert_eq!(rows.pitch(rect.center()), pitch);
                assert_eq!(rows.rect(pitch), Some(rect));
            }
            assert_eq!(rows.iter().last().unwrap().0, rows.low + 11);
            lows.push(rows.low);
            // Two half rows make one.
            view.scroll_pitch(0.5, None);
            view.scroll_pitch(0.5, None);
        }
        let mut expected: Vec<u8> = (0..=116).collect();
        expected.resize(200, 116);
        assert_eq!(lows, expected, "the top row stops at G9");
        view.scroll_pitch(-1000.0, None);
        assert_eq!(view.low, 0);
        assert_eq!(scrolled(127, i32::MAX / 2, None), 127);
        assert_eq!(scrolled(0, i32::MIN / 2, None), 0);
    }

    #[test]
    fn folded_scrolling_steps_through_the_scale_and_stops_at_its_ends() {
        let c_major = crate::music::scale_notes(0, crate::music::Scale::Major);
        assert_eq!(scrolled(61, 1, Some(&c_major)), 64, "C#4 counts as D4");
        assert_eq!(scrolled(64, -2, Some(&c_major)), 60);
        assert_eq!(scrolled(5, -9, Some(&c_major)), 0);
        assert_eq!(scrolled(120, 9, Some(&c_major)), 127);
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
