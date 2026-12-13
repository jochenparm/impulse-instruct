//! Apply the Soft machine tokens to egui's standard widgets in the window.
use egui::{Context, FontId, Frame, Stroke, TextStyle, Theme, vec2};

use super::tokens::*;

pub(super) fn install(ctx: &Context) {
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |style| {
        style.text_styles.extend([
            (TextStyle::Small, FontId::proportional(CAPTION)),
            (TextStyle::Body, FontId::proportional(BODY)),
            (TextStyle::Button, FontId::proportional(BODY)),
            (TextStyle::Heading, FontId::proportional(HEADING)),
            (TextStyle::Monospace, FontId::monospace(BODY)),
        ]);
        style.animation_time = TRANSITION_SECONDS;
        style.spacing.item_spacing = vec2(SPACE_SM, SPACE_XS);
        style.spacing.button_padding = vec2(SPACE_MD, SPACE_XS);
        style.spacing.interact_size = vec2(BUTTON_HEIGHT, BUTTON_HEIGHT);
        let v = &mut style.visuals;
        v.panel_fill = GROUND;
        v.window_fill = PANEL;
        v.faint_bg_color = RAISED;
        v.extreme_bg_color = GROUND;
        v.text_edit_bg_color = Some(GROUND);
        v.weak_text_color = Some(TEXT_MUTED);
        v.window_stroke = Stroke::new(HAIRLINE, LINE_STRONG);
        v.window_corner_radius = RADIUS_LARGE.into();
        v.menu_corner_radius = RADIUS_MEDIUM.into();
        v.window_shadow = PANEL_SHADOW;
        v.popup_shadow = PANEL_SHADOW;
        v.selection.bg_fill = CONTROL;
        v.selection.stroke = Stroke::new(STROKE_WIDTH, TEXT);
        v.warn_fg_color = METER_HOT;
        v.error_fg_color = METER_CLIP;
        let w = &mut v.widgets;
        for (visual, fill, line) in [
            (&mut w.noninteractive, PANEL, LINE),
            (&mut w.inactive, RAISED, LINE_STRONG),
            (&mut w.hovered, CONTROL, TEXT_MUTED),
            (&mut w.active, CONTROL, TEXT),
            (&mut w.open, CONTROL, LINE_STRONG),
        ] {
            visual.bg_fill = fill;
            visual.weak_bg_fill = fill;
            visual.fg_stroke = Stroke::new(HAIRLINE, TEXT);
            visual.bg_stroke = Stroke::new(HAIRLINE, line);
            visual.corner_radius = RADIUS_SMALL.into();
        }
    });
}

pub(super) fn panel() -> Frame {
    Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(HAIRLINE, PANEL_HIGHLIGHT))
        .corner_radius(RADIUS_PANEL)
        .outer_margin(PANEL_MARGIN)
        .inner_margin(PANEL_INSET as i8)
        .shadow(PANEL_SHADOW)
}

/// An inset group on a panel card.
pub(in crate::ui) fn inner_card() -> Frame {
    Frame::new()
        .fill(RAISED)
        .corner_radius(RADIUS_INNER)
        .inner_margin(SPACE_SM as i8)
        .stroke(Stroke::new(HAIRLINE, PANEL_HIGHLIGHT))
}
