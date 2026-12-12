//! Musical time is measured in ticks; the viewport is independent of panel width.
use crate::model::Placement;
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
    use crate::ui::next::time_axis::Scale;
    use egui::{Rect, pos2, vec2};

    #[test]
    fn musical_time_and_bar_edges_round_trip_after_scrolling_and_zooming() {
        const BAR: u32 = 3840;
        let rect = Rect::from_min_size(pos2(40.0, 0.0), vec2(256.0, 30.0));
        for (start_bar, zoom) in [(0, 8.0), (12, 4.0), (2112, 1.0)] {
            let first = start_bar * BAR;
            let axis = Scale::timeline(BAR).axis(f64::from(first), zoom, rect);
            for fraction in [0.0, 0.25, 0.5, 1.0] {
                let tick = f64::from(first) + axis.span * fraction;
                assert_eq!(axis.at(axis.x(tick)), tick);
            }
            let boundary = axis.x(f64::from(first + BAR));
            assert_eq!(axis.containing_bar(boundary - 0.25, BAR), first);
            assert_eq!(axis.containing_bar(boundary, BAR), first + BAR);
        }
    }

    #[test]
    fn zoom_preserves_the_time_under_an_off_centre_pointer() {
        let rect = Rect::from_min_size(pos2(190.0, 0.0), vec2(613.0, 50.0));
        let axis = Scale::timeline(3840).axis(7680.0, 1.0, rect);
        let x = 444.0;
        for zoom in [0.75, 2.75, 16.0] {
            let next = Scale::timeline(3840).zoom_at(axis, x, zoom);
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
            offset: 0,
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
