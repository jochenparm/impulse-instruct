// ─── ui/widgets/mod.rs ───────────────────────────────────────────────────────
// Custom widgets: rotary knob, pan slider, step button, embossed button, LED.

pub mod emboss;
pub mod pan;
pub mod step;

mod knob;

pub use emboss::button_emboss;
pub use knob::knob;
pub use pan::pan_slider;
pub use step::step_button;

use egui::{Pos2, Sense, Stroke, Ui, Vec2};

use super::theme;

/// How a control is marked: free for anyone, locked by you (agents leave
/// it alone), or the agents' focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamMode {
    Free,
    UserOwned,
    LlmFocus,
}

// ─── Knob geometry constants ────────────────────────────────────────────────
/// Body radius as fraction of widget half-width (same for flat and chrome).
pub(crate) const KNOB_BODY_R: f32 = 0.38;
/// Value arc radius as fraction of body radius (outside the body circle).
pub(crate) const KNOB_ARC_R: f32 = 1.055;

/// Read the active touch-paint mode from the shared egui context data.
/// Returns `None` when the user is in normal (drag) mode.
pub(crate) fn touch_mode(ui: &Ui) -> Option<ParamMode> {
    ui.ctx()
        .data(|d| d.get_temp::<Option<ParamMode>>(egui::Id::unique("touch_mode")))
        .flatten()
}

/// Check if a directional key is held, including WASD if `wasd_as_arrows` is set.
/// Reads the flag from egui temp data (written by the update loop each frame).
/// Check if Ctrl is effectively held — physical key OR footer lock.
/// This is the modifier that cycles param lock modes when clicking knobs.
/// (Alt would collide with window managers / OS menus.)
pub(crate) fn ctrl_effective(ctx: &egui::Context) -> bool {
    let key = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
    let locked = ctx
        .data(|d| d.get_temp::<bool>(egui::Id::unique("ctrl_locked")))
        .unwrap_or(false);
    key || locked
}

pub(crate) fn dir_key_down(ui: &Ui, arrow: egui::Key, wasd: egui::Key) -> bool {
    let wasd_on = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(egui::Id::unique("wasd_as_arrows")))
        .unwrap_or(false);
    ui.input(|i| i.key_down(arrow) || (wasd_on && i.key_down(wasd)))
}

/// Short character label for the mode indicator button on sliders.
pub(crate) fn mode_char(mode: ParamMode) -> &'static str {
    match mode {
        ParamMode::Free => "·",
        ParamMode::UserOwned => "U",
        ParamMode::LlmFocus => "F",
    }
}

/// Hover tooltip text for non-default modes. Returns None for Free so that
/// ordinary untouched knobs don't show a lock hint — only those the user
/// (or the LLM) has deliberately marked get the explanatory tooltip.
pub(crate) fn mode_tooltip(mode: ParamMode) -> Option<&'static str> {
    match mode {
        ParamMode::Free => None,
        ParamMode::UserOwned => Some(
            "Locked - LLM ignores this param, you still control it.\nCtrl+click to cycle: U → F → ·",
        ),
        ParamMode::LlmFocus => {
            Some("Focused - model will actively drive this param.\nCtrl+click to cycle: F → · → U")
        }
    }
}

pub fn led(ui: &mut Ui, active: bool) {
    let size = Vec2::new(8.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        let color = if active { theme::CHALK } else { theme::SLATE };
        ui.painter().circle_filled(rect.center(), 3.5, color);
    }
}

// ─── Section Header ───────────────────────────────────────────────────────────

pub fn section_header(ui: &mut Ui, label: &str) {
    ui.add_space(4.0);
    let resp = ui.label(
        egui::RichText::new(label)
            .monospace()
            .size(9.5)
            .color(theme::SMOKE),
    );
    // 1px rule line below — sub-panel separator cue
    let rule_y = resp.rect.max.y + 1.0;
    let rule_x0 = resp.rect.min.x;
    let rule_x1 = ui.max_rect().max.x;
    ui.painter().line_segment(
        [Pos2::new(rule_x0, rule_y), Pos2::new(rule_x1, rule_y)],
        Stroke::new(1.0, theme::SLATE),
    );
    ui.add_space(2.0);
}

// ─── XY Pad ──────────────────────────────────────────────────────────────────
