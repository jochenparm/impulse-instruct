//! A key cap that names a shortcut, such as "Ctrl K".
use std::sync::Arc;

use egui::{FontId, Galley, Response, Sense, Stroke, StrokeKind, Ui, vec2};

use super::tokens as t;

fn label(ui: &Ui, keys: &str) -> Arc<Galley> {
    ui.painter()
        .layout_no_wrap(keys.into(), FontId::monospace(t::CAPTION), t::TEXT_MUTED)
}

/// The width `keycap` takes for `keys`.
pub fn keycap_width(ui: &Ui, keys: &str) -> f32 {
    label(ui, keys).size().x + t::SPACE_MD
}

pub fn keycap(ui: &mut Ui, keys: &str) -> Response {
    let text = label(ui, keys);
    let (rect, response) =
        ui.allocate_exact_size(text.size() + vec2(t::SPACE_MD, t::SPACE_XS), Sense::hover());
    ui.painter().rect(
        rect,
        t::RADIUS_SMALL,
        t::PANEL,
        Stroke::new(t::HAIRLINE, t::LINE_STRONG),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - text.size() * 0.5, text, t::TEXT_MUTED);
    response.on_hover_text(keys)
}
