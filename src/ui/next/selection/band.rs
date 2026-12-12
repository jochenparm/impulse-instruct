//! A selection rectangle belongs to the widget where the primary press began.
use egui::{Id, PointerButton, Pos2, Rect, Response, Stroke, StrokeKind, Ui, Vec2};

use super::super::tokens;

#[derive(Clone, Copy)]
pub(in super::super) struct Band {
    owner: Id,
    anchor: Vec2,
    pub(in super::super) extend: bool,
}

impl Band {
    pub(in super::super) fn start(response: &Response, content_origin: Pos2) -> Option<Self> {
        if !response.drag_started_by(PointerButton::Primary) {
            return None;
        }
        response.ctx.input(|input| {
            Some(Self {
                owner: response.id,
                anchor: input.pointer.press_origin()? - content_origin,
                extend: input.modifiers.shift,
            })
        })
    }

    pub(in super::super) fn bounds(
        self,
        ui: &Ui,
        origin: Pos2,
        clip: Rect,
    ) -> Option<(Rect, bool)> {
        let released = ui.ctx().drag_stopped_id() == Some(self.owner)
            && ui.input(|i| i.pointer.button_released(PointerButton::Primary));
        if !released && ui.ctx().dragged_id() != Some(self.owner) {
            return None;
        }
        let pointer = ui.ctx().pointer_latest_pos()?;
        let area = Rect::from_two_pos(self.anchor(origin), clip.clamp(pointer)).intersect(clip);
        Some((area, released))
    }

    pub(in super::super) fn anchor(self, content_origin: Pos2) -> Pos2 {
        content_origin + self.anchor
    }

    pub(in super::super) fn paint(ui: &Ui, area: Rect) {
        let p = ui.painter();
        p.rect_filled(
            area,
            tokens::RADIUS_SMALL,
            tokens::TEXT.gamma_multiply(0.10),
        );
        p.rect_stroke(
            area,
            tokens::RADIUS_SMALL,
            Stroke::new(tokens::HAIRLINE, tokens::TEXT_MUTED),
            StrokeKind::Inside,
        );
    }
}
