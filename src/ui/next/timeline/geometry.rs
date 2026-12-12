//! Musical time is measured in ticks; the viewport is independent of panel width.
use crate::model::{Meter, Placement};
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

    pub fn containing_bar(self, x: f32, meter: Meter<'_>) -> u32 {
        meter
            .bar_start(self.at(x).max(0.0) as u64)
            .min(u64::from(u32::MAX)) as u32
    }

    pub fn delta(self, points: f32) -> f64 {
        f64::from(points / self.rect.width().max(1.0)) * self.span
    }

    pub fn zoom_at(self, x: f32, new_span: f64) -> f64 {
        let fraction = ((x - self.rect.left()) / self.rect.width().max(1.0)).clamp(0.0, 1.0);
        (self.at(x) - f64::from(fraction) * new_span).clamp(0.0, f64::from(u32::MAX) - new_span)
    }
}

/// What an edit snaps to: steps of ticks from 0, or the song's bar lines, or
/// the beats of the bar it is in.
#[derive(Clone, Copy)]
pub(super) enum Snap<'a> {
    Ticks(u32),
    Bars(Meter<'a>),
    Beats(Meter<'a>),
}

/// The beats of bar `bar` of `meter`, from its line: the beats of its time
/// signature, evenly across it. Beat snapping and the ruler both use them.
pub(super) fn beats(meter: Meter<'_>, bar: u64) -> impl Iterator<Item = u64> {
    let (from, len) = (meter.tick_of_bar(bar), meter.ticks_per_bar(bar));
    let count = u64::from(meter.signature_at(from).0.max(1));
    (0..count).map(move |beat| from + beat * (len / count).max(1))
}

/// The nearest point of `grid` to `tick` (the later one halfway).
pub(super) fn snap(tick: f64, grid: Snap<'_>) -> u32 {
    let nearest = |from: u64, step: u64, to: u64| {
        let steps = ((tick - from as f64) / step as f64).round().max(0.0) as u64;
        (from + steps * step).min(to)
    };
    let at = tick.max(0.0) as u64;
    let snapped = match grid {
        Snap::Ticks(step) => nearest(0, u64::from(step.max(1)), u64::MAX),
        Snap::Bars(meter) => {
            let (from, to) = (meter.bar_start(at), meter.next_bar(at as f64));
            nearest(from, to - from, to)
        }
        Snap::Beats(meter) => {
            let bar = meter.bar_of(at);
            let distance = |line: u64| (line as f64 - tick).abs();
            (beats(meter, bar).chain([meter.tick_of_bar(bar + 1)])).fold(0, |best, line| {
                match distance(line) <= distance(best) {
                    true => line,
                    false => best,
                }
            })
        }
    };
    snapped.min(u64::from(u32::MAX)) as u32
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    Move,
    Resize,
}

impl Edit {
    pub fn apply(self, p: Placement, delta: f64, grid: Snap<'_>) -> Placement {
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
    fn musical_time_and_bar_edges_round_trip_after_scrolling_and_zooming() {
        const BAR: u32 = 3840;
        let four = Meter {
            num: 4,
            den: 4,
            changes: &[],
            start: 0,
            cycle: None,
        };
        let rect = Rect::from_min_size(pos2(40.0, 0.0), vec2(256.0, 30.0));
        for (start_bar, zoom) in [(0, 8.0), (12, 4.0), (2112, 1.0)] {
            let first = start_bar * BAR;
            let axis = Axis::new(f64::from(first), zoom, BAR, rect);
            for fraction in [0.0, 0.25, 0.5, 1.0] {
                let tick = f64::from(first) + axis.span * fraction;
                assert_eq!(axis.at(axis.x(tick)), tick);
            }
            let boundary = axis.x(f64::from(first + BAR));
            assert_eq!(axis.containing_bar(boundary - 0.25, four), first);
            assert_eq!(axis.containing_bar(boundary, four), first + BAR);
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
    fn snapping_to_bars_and_beats_follows_the_meter() {
        // 4/4, then 7/8 from bar 3 (on 7680): its beats are eighths.
        let changes = [crate::model::MeterChange {
            bar: 3,
            num: 7,
            den: 8,
        }];
        let meter = Meter {
            num: 4,
            den: 4,
            changes: &changes,
            start: 0,
            cycle: None,
        };
        assert_eq!(snap(7000.0, Snap::Bars(meter)), 7680);
        assert_eq!(snap(9500.0, Snap::Bars(meter)), 11_040);
        assert_eq!(snap(9000.0, Snap::Bars(meter)), 7680);
        assert_eq!(snap(11_000.0, Snap::Beats(meter)), 11_040);
        assert_eq!(snap(8000.0, Snap::Beats(meter)), 8160);
        assert_eq!(snap(1900.0, Snap::Beats(meter)), 1920);
    }

    #[test]
    fn dragging_snaps_the_moved_edge_and_preserves_a_positive_extent() {
        let p = Placement {
            clip: ClipId(3),
            start: 1900,
            len: 1980,
            offset: 0,
        };
        assert_eq!(
            Edit::Move.apply(p, 2000.0, Snap::Ticks(960)),
            Placement { start: 3840, ..p }
        );
        assert_eq!(
            Edit::Resize.apply(p, 2000.0, Snap::Ticks(960)),
            Placement { len: 3860, ..p }
        );
        assert_eq!(Edit::Resize.apply(p, -9000.0, Snap::Ticks(960)).len, 1);
        assert_eq!(Edit::Move.apply(p, -9000.0, Snap::Ticks(960)).start, 0);
        assert_eq!(
            Edit::Move.apply(p, f64::MAX, Snap::Ticks(1)).end(),
            u32::MAX
        );
    }
}
