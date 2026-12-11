//! A stat tile: a small muted caption above a value in mono, on a recessed tile.
use egui::{FontId, Frame, Margin, RichText, Stroke, Ui, vec2};

use super::{font, tokens as t};

/// `value` draws the value; a drag value or a picker keeps its own behaviour.
pub fn stat<R>(ui: &mut Ui, caption: &str, value: impl FnOnce(&mut Ui) -> R) -> R {
    let tile = Frame::new()
        .fill(t::RAISED)
        .corner_radius(t::RADIUS_SMALL)
        .inner_margin(Margin::symmetric(t::SPACE_MD as i8, t::SPACE_XS as i8))
        .show(ui, |ui| {
            ui.set_min_height(t::STAT_HEIGHT - t::SPACE_SM);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = t::HAIRLINE;
                ui.label(RichText::new(caption).size(t::CAPTION).color(t::TEXT_MUTED));
                ui.horizontal(|ui| {
                    let style = ui.style_mut();
                    style.override_font_id = Some(FontId::new(t::BODY, font::numeric_medium()));
                    style.spacing.interact_size.y = t::BODY + t::SPACE_XS;
                    style.spacing.button_padding = vec2(t::HAIRLINE, t::HAIRLINE);
                    for w in [
                        &mut style.visuals.widgets.inactive,
                        &mut style.visuals.widgets.hovered,
                        &mut style.visuals.widgets.active,
                        &mut style.visuals.widgets.open,
                    ] {
                        w.bg_stroke = Stroke::NONE;
                        w.weak_bg_fill = t::CLEAR;
                        w.bg_fill = t::CLEAR;
                    }
                    value(ui)
                })
                .inner
            })
            .inner
        });
    let r = tile.response.rect;
    let inset = f32::from(t::RADIUS_SMALL);
    ui.painter().line_segment(
        [
            r.left_top() + vec2(inset, t::HAIRLINE),
            r.right_top() + vec2(-inset, t::HAIRLINE),
        ],
        Stroke::new(t::HAIRLINE, t::WELL_EDGE),
    );
    tile.inner
}
