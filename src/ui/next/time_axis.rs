//! Musical time and ruler navigation shared by arrangement and clip editors.
use super::{clip_meter::ClipMeter, state::ZOOM, tokens::*};
use crate::model::Meter;
use egui::{Align2, FontId, Rect, Response, Sense, Stroke, Ui, pos2};

#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub first: f64,
    pub span: f64,
    pub rect: Rect,
}

impl Axis {
    pub fn x(self, tick: impl Into<f64>) -> f32 {
        self.rect.left() + ((tick.into() - self.first) / self.span) as f32 * self.rect.width()
    }

    pub fn at(self, x: f32) -> f64 {
        self.first + self.delta(x - self.rect.left())
    }

    pub fn tick(self, x: f32, len: u32) -> u32 {
        (self.at(x) as u32).min(len.saturating_sub(1))
    }

    pub fn containing_bar(self, x: f32, meter: Meter<'_>) -> u32 {
        meter
            .bar_start(self.at(x).max(0.0) as u64)
            .min(u64::from(u32::MAX)) as u32
    }

    pub fn delta(self, points: f32) -> f64 {
        f64::from(points / self.rect.width().max(1.0)) * self.span
    }
}

/// The first clip bar can begin partway through a song beat.
pub(super) fn beats(meter: ClipMeter<'_>, bar: u64) -> impl Iterator<Item = u64> {
    let from = meter.tick_of_bar(bar);
    let to = meter.tick_of_bar(bar + 1);
    let step = meter.beat_ticks(from) as usize;
    std::iter::once(from).chain((meter.next_beat(from)..to).step_by(step))
}

/// The song's bar lines in view: each bar (from 0) and where it starts.
pub(super) fn bar_lines(axis: Axis, meter: ClipMeter<'_>) -> impl Iterator<Item = (u64, f32)> {
    let first = meter.bar_of(axis.first.max(0.0) as u64);
    let last = meter.bar_of((axis.first + axis.span).max(0.0) as u64) + 1;
    (first..=last).map(move |b| (b, axis.x(meter.tick_of_bar(b) as f64)))
}

/// Each visible bar decides whether its own beats are far enough apart.
pub(super) fn beat_lines(axis: Axis, meter: ClipMeter<'_>) -> impl Iterator<Item = f32> {
    bar_lines(axis, meter)
        .filter(move |(bar, _)| {
            let beat = meter.beat_ticks(meter.tick_of_bar(*bar));
            f64::from(beat) >= axis.delta(SPACE_SM)
        })
        .flat_map(move |(bar, _)| beats(meter, bar).skip(1))
        .map(move |tick| axis.x(tick as f64))
}

/// The arrangement uses a fixed tick scale. Clip zoom counts bars from the visible origin.
#[derive(Clone, Copy)]
pub(super) enum Scale<'a> {
    Timeline(Meter<'a>),
    Clip(ClipMeter<'a>, u32),
}

impl<'a> Scale<'a> {
    fn meter(self) -> ClipMeter<'a> {
        match self {
            Self::Timeline(meter) => ClipMeter::new(meter, 0),
            Self::Clip(meter, _) => meter,
        }
    }

    pub fn axis(self, first: f64, zoom: f32, rect: Rect) -> Axis {
        match self {
            Self::Timeline(meter) => {
                let end = f64::from(u32::MAX);
                let span = (meter.ticks_per_bar(0) as f64 * 8.0 / f64::from(zoom)).clamp(1.0, end);
                Axis {
                    first: first.clamp(0.0, end - span),
                    span,
                    rect,
                }
            }
            Self::Clip(meter, len) => {
                let bars = 1.0 / f64::from(zoom);
                let last = meter.bars_at_tick(f64::from(len));
                let latest = meter
                    .tick_at_bars((last - bars).max(0.0))
                    .min(f64::from(len - 1));
                let first = first.clamp(0.0, latest);
                let end = meter
                    .tick_at_bars(meter.bars_at_tick(first) + bars)
                    .min(f64::from(len));
                Axis {
                    first,
                    span: (end - first).max(1.0),
                    rect,
                }
            }
        }
    }

    pub fn zoom_at(self, axis: Axis, x: f32, zoom: f32) -> Axis {
        let zoomed = |first| self.axis(first, zoom, axis.rect);
        let fraction = ((x - axis.rect.left()) / axis.rect.width().max(1.0)).clamp(0.0, 1.0);
        let fraction = f64::from(fraction);
        let mut next = zoomed(axis.first + fraction * (axis.span - zoomed(axis.first).span));
        if let Self::Clip(_, len) = self {
            // Across a meter change the span depends on the new origin. Find the
            // origin that keeps the tick under the pointer, within the clip bounds.
            let anchor = |a: Axis| a.first + fraction * a.span;
            let target = anchor(axis);
            let (mut lo, mut hi) = (0.0, zoomed(f64::from(len)).first);
            for _ in 0..40 {
                let at = anchor(next);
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
                next = zoomed((lo + hi) / 2.0);
            }
        }
        next
    }

    pub fn navigate(self, axis: Axis, x: f32, zoom: &mut f32, factor: f32, pan: f32) -> Axis {
        if factor != 1.0 {
            *zoom = (*zoom * factor).clamp(*ZOOM.start(), *ZOOM.end());
            self.zoom_at(axis, x, *zoom)
        } else {
            self.axis(axis.first - axis.delta(pan), *zoom, axis.rect)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Wheel {
    /// Pinch and horizontal wheel already navigated the arrangement grid.
    Arrangement,
    Editor,
    /// Preserve the vertical wheel for the inspector when Detail overflows.
    ScrollingEditor,
}

/// The ruler consumes its vertical wheel before its containing scroll panel. Pinches
/// and horizontal wheel movements on the arrangement are handled over its entire grid.
pub(super) fn ruler(
    ui: &Ui,
    id: &str,
    axis: Axis,
    scale: Scale<'_>,
    zoom: &mut f32,
    wheel: Wheel,
) -> (Axis, Response) {
    let r = axis.rect;
    let response = ui.interact(r, ui.scope_id().with(id), Sense::click_and_drag());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Slider,
            true,
            if wheel == Wheel::ScrollingEditor {
                "Bars · drag to scroll, Ctrl+wheel to zoom"
            } else {
                "Bars · drag to scroll, wheel to zoom"
            },
        )
    });
    crate::ui::probe::identify(&response, id);
    let mut axis = axis;
    if ui.rect_contains_pointer(r)
        && !ui.input(|i| i.pointer.any_down())
        && let Some(p) = ui.ctx().pointer_hover_pos()
    {
        let (pinch, scroll) = ui.ctx().input_mut(|i| {
            let mut scroll = i.smooth_scroll_delta;
            i.smooth_scroll_delta.x = 0.0;
            if wheel == Wheel::ScrollingEditor {
                scroll.y = 0.0;
            } else {
                i.smooth_scroll_delta.y = 0.0;
            }
            (i.zoom_delta(), scroll)
        });
        let factor = if wheel != Wheel::Arrangement && pinch != 1.0 {
            pinch
        } else {
            (scroll.y * ui.ctx().options(|o| o.input_options.scroll_zoom_speed)).exp()
        };
        let pan = if wheel == Wheel::Arrangement {
            0.0
        } else {
            scroll.x
        };
        axis = scale.navigate(axis, p.x, zoom, factor, pan);
    } else if response.dragged() {
        axis = scale.axis(axis.first - axis.delta(response.drag_delta().x), *zoom, r);
    }
    let paint = ui.painter_at(r);
    let meter = scale.meter();
    for x in beat_lines(axis, meter) {
        paint.vline(
            x,
            (r.bottom() - SPACE_XS)..=r.bottom(),
            Stroke::new(HAIRLINE, LINE_STRONG),
        );
    }
    let label_y = if wheel == Wheel::Arrangement {
        r.bottom() - SPACE_MD
    } else {
        r.center().y
    };
    let mut previous = f32::NEG_INFINITY;
    for (b, x) in bar_lines(axis, meter) {
        paint.vline(
            x,
            (r.bottom() - SPACE_SM)..=r.bottom(),
            Stroke::new(HAIRLINE, TEXT_MUTED),
        );
        if x >= r.left() && x - previous >= ROW_HEIGHT {
            paint.text(
                pos2(x + SPACE_XS, label_y),
                Align2::LEFT_CENTER,
                (b + 1).to_string(),
                FontId::monospace(CAPTION),
                TEXT,
            );
            previous = x;
        }
    }
    (axis, response)
}
