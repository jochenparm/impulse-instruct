//! Musical time is measured in ticks; the viewport is independent of panel width.
use crate::model::Placement;
use egui::Rect;

#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub first: f64,
    pub span: f64,
    pub rect: Rect,
}

impl Axis {
    pub fn new(first: f64, zoom: f32, bar: u32, rect: Rect) -> Self {
        let span = f64::from(bar) * 8.0 / f64::from(zoom);
        Self {
            first: first.clamp(0.0, f64::from(u32::MAX) - span),
            span,
            rect,
        }
    }

    pub fn x(self, tick: f64) -> f32 {
        self.rect.left() + ((tick - self.first) / self.span) as f32 * self.rect.width()
    }

    pub fn at(self, x: f32) -> f64 {
        self.first + self.delta(x - self.rect.left())
    }

    pub fn delta(self, points: f32) -> f64 {
        f64::from(points / self.rect.width().max(1.0)) * self.span
    }

    pub fn zoom_at(self, x: f32, new_span: f64) -> f64 {
        let fraction = ((x - self.rect.left()) / self.rect.width().max(1.0)).clamp(0.0, 1.0);
        (self.at(x) - f64::from(fraction) * new_span).clamp(0.0, f64::from(u32::MAX) - new_span)
    }
}

/// Round a partial beat up so that a pending change never reads "in 0 beats".
pub(super) fn countdown(ticks: u64, bar: u32, numerator: u8) -> String {
    let beats_per_bar = u64::from(numerator.max(1));
    let beat = u64::from(bar) / beats_per_bar;
    let beats = ticks.div_ceil(beat);
    let (n, unit) = if beats.is_multiple_of(beats_per_bar) {
        (beats / beats_per_bar, "bar")
    } else {
        (beats, "beat")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

pub(super) fn snap(tick: f64, grid: u32) -> u32 {
    ((tick / f64::from(grid)).round() * f64::from(grid)) as u32
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    Move,
    Resize,
}

impl Edit {
    pub fn apply(self, p: Placement, delta: f64, grid: u32) -> Placement {
        match self {
            Self::Move => Placement {
                start: snap(f64::from(p.start) + delta, grid).min(u32::MAX - p.len),
                ..p
            },
            Self::Resize => Placement {
                len: snap(f64::from(p.end()) + delta, grid)
                    .saturating_sub(p.start)
                    .max(1),
                ..p
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ClipId;
    use egui::{pos2, vec2};

    #[test]
    fn countdown_uses_the_meters_beat_and_keeps_the_final_beat_visible() {
        let bar = crate::model::bar_ticks(6, 8);
        for (ticks, expected) in [
            (1, "1 beat"),
            (481, "2 beats"),
            (2880, "1 bar"),
            (5760, "2 bars"),
        ] {
            assert_eq!(countdown(ticks, bar, 6), expected);
        }
    }

    #[test]
    fn zoom_preserves_the_time_under_an_off_centre_pointer() {
        let rect = Rect::from_min_size(pos2(190.0, 0.0), vec2(613.0, 50.0));
        let axis = Axis::new(7680.0, 1.0, 3840, rect);
        let x = 444.0;
        for zoom in [0.75, 2.75, 16.0] {
            let span = Axis::new(0.0, zoom, 3840, rect).span;
            let next = Axis::new(axis.zoom_at(x, span), zoom, 3840, rect);
            assert!((axis.at(x) - next.at(x)).abs() < 0.01);
            assert!((next.x(next.at(x)) - x).abs() < 0.001);
        }
    }

    #[test]
    fn dragging_snaps_the_moved_edge_and_preserves_a_positive_extent() {
        let p = Placement {
            clip: ClipId(3),
            start: 1900,
            len: 1980,
        };
        assert_eq!(
            Edit::Move.apply(p, 2000.0, 960),
            Placement { start: 3840, ..p }
        );
        assert_eq!(
            Edit::Resize.apply(p, 2000.0, 960),
            Placement { len: 3860, ..p }
        );
        assert_eq!(Edit::Resize.apply(p, -9000.0, 960).len, 1);
        assert_eq!(Edit::Move.apply(p, -9000.0, 960).start, 0);
        assert_eq!(Edit::Move.apply(p, f64::MAX, 1).end(), u32::MAX);
    }
}
