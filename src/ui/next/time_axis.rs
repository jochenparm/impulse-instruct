//! Musical time and ruler navigation shared by arrangement and clip editors.
use super::{state::ZOOM, tokens::*};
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

    pub fn containing_bar(self, x: f32, bar: u32) -> u32 {
        self.at(x) as u32 / bar * bar
    }

    pub fn delta(self, points: f32) -> f64 {
        f64::from(points / self.rect.width().max(1.0)) * self.span
    }

    pub fn divisions(self, ticks: u32) -> impl Iterator<Item = (u32, f32)> {
        let first = (self.first / f64::from(ticks)).floor() as u32;
        let last = ((self.first + self.span) / f64::from(ticks)).ceil() as u32;
        (first..=last).map(move |d| (d, self.x(f64::from(d) * f64::from(ticks))))
    }
}

/// Arrangement time can extend beyond existing material. Clip time ends at the loop length.
#[derive(Clone, Copy)]
pub(super) struct Scale {
    nominal: f64,
    end: f64,
}

impl Scale {
    pub fn timeline(bar: u32) -> Self {
        Self {
            nominal: f64::from(bar) * 8.0,
            end: f64::from(u32::MAX),
        }
    }

    pub fn clip(bar: u32, len: u32) -> Self {
        Self {
            nominal: f64::from(bar),
            end: f64::from(len.max(1)),
        }
    }

    pub fn axis(self, first: f64, zoom: f32, rect: Rect) -> Axis {
        let span = (self.nominal / f64::from(zoom)).clamp(1.0, self.end);
        Axis {
            first: first.clamp(0.0, self.end - span),
            span,
            rect,
        }
    }

    pub fn zoom_at(self, axis: Axis, x: f32, zoom: f32) -> Axis {
        let next = self.axis(axis.first, zoom, axis.rect);
        let fraction = ((x - axis.rect.left()) / axis.rect.width().max(1.0)).clamp(0.0, 1.0);
        self.axis(
            axis.first + f64::from(fraction) * (axis.span - next.span),
            zoom,
            axis.rect,
        )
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
    scale: Scale,
    zoom: &mut f32,
    tempo: crate::model::Tempo,
    wheel: Wheel,
) -> (Axis, Response) {
    let bar = tempo.bar_ticks();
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
    let beat = bar / u32::from(tempo.num);
    if axis.x(beat) - axis.x(0) >= SPACE_SM {
        for (_, x) in axis.divisions(beat) {
            paint.vline(
                x,
                (r.bottom() - SPACE_XS)..=r.bottom(),
                Stroke::new(HAIRLINE, LINE_STRONG),
            );
        }
    }
    let label_y = if wheel == Wheel::Arrangement {
        r.bottom() - SPACE_MD
    } else {
        r.center().y
    };
    let mut previous = f32::NEG_INFINITY;
    for (b, x) in axis.divisions(bar) {
        paint.vline(
            x,
            (r.bottom() - SPACE_SM)..=r.bottom(),
            Stroke::new(HAIRLINE, TEXT_MUTED),
        );
        if x >= r.left() && x - previous >= ROW_HEIGHT {
            paint.text(
                pos2(x + SPACE_XS, label_y),
                Align2::LEFT_CENTER,
                (u64::from(b) + 1).to_string(),
                FontId::monospace(CAPTION),
                TEXT,
            );
            previous = x;
        }
    }
    (axis, response)
}
