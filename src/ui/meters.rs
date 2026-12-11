use egui::{Align2, FontId, Rect, RichText, Sense, Ui, pos2, vec2};

use super::theme;
use crate::audio::lin_to_db;
use crate::engine::device::Chains;
use crate::engine::meter::EngineLine;
use crate::engine::supervisor::{Level, SlotState, StripInfo};

const FLOOR_DB: f32 = -60.0;

fn meter_fraction(gain: f32) -> f32 {
    ((lin_to_db(gain) - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

fn db_text(gain: f32) -> String {
    if gain > 0.0 {
        format!("{:.1}", lin_to_db(gain))
    } else {
        "−∞".into()
    }
}

fn readout(level: Option<&Level>) -> String {
    let Some(level) = level else {
        return "No audio meter available for this strip.".into();
    };
    format!(
        "L  {} dBFS   held {} dBFS\nR  {} dBFS   held {} dBFS",
        db_text(level.level[0]),
        db_text(level.held[0]),
        db_text(level.level[1]),
        db_text(level.held[1])
    )
}

pub(super) fn stereo(ui: &mut Ui, name: &str, level: Option<&Level>) {
    let (rect, response) = ui.allocate_exact_size(vec2(110.0, 20.0), Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Meter,
            ui.is_enabled(),
            format!("{name}\n{}", readout(level)),
        )
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    let current = level.map_or([0.0; 2], |row| row.level.map(meter_fraction));
    if current.iter().any(|&value| value > 0.0) {
        // Live inputs and effect tails can sound while the transport is stopped.
        ui.ctx().request_repaint_after(super::PLAYING_FRAME);
    }
    let painter = ui.painter();
    for (side, label) in ["L", "R"].into_iter().enumerate() {
        let y = rect.top() + 5.0 + 10.0 * side as f32;
        painter.text(
            pos2(rect.left(), y),
            Align2::LEFT_CENTER,
            label,
            FontId::monospace(9.0),
            theme::FOG,
        );
        let bar = Rect::from_min_max(
            pos2(rect.left() + 10.0, y - 3.0),
            pos2(rect.right(), y + 3.0),
        );
        painter.rect_filled(bar, 0.0, theme::SLATE);
        if let Some(level) = level {
            let lit = current[side];
            if lit > 0.0 {
                painter.rect_filled(
                    Rect::from_x_y_ranges(
                        bar.left()..=bar.left() + lit * bar.width(),
                        bar.y_range(),
                    ),
                    0.0,
                    theme::FOG,
                );
            }
            let held = meter_fraction(level.held[side]);
            if held > 0.0 {
                let x = bar.left() + held * (bar.width() - 2.0);
                let color = if level.held[side] > 1.0 {
                    ui.visuals().error_fg_color
                } else {
                    theme::GHOST
                };
                painter.rect_filled(
                    Rect::from_x_y_ranges(x..=x + 2.0, bar.y_range()),
                    0.0,
                    color,
                );
            }
        }
    }
    response.on_hover_ui(|ui| {
        ui.monospace(readout(level));
    });
}

pub(super) fn engine_line(
    ui: &mut Ui,
    line: EngineLine,
    slots: &[StripInfo],
    chains: Option<&Chains>,
) {
    super::probe::identified(
        ui.label(format!("Audio load {:.0}%", line.load * 100.0)),
        "mixer.engine.load",
    )
    .on_hover_ui(|ui| {
        ui.label(format!(
            "Recent peak {:.0}% of the audio period",
            line.peak * 100.0
        ));
        ui.label(if line.realtime {
            "Audio thread has real-time priority"
        } else {
            "Audio thread has normal priority"
        });
        ui.label(format!(
            "{} blocks processed · {} device errors",
            line.blocks, line.device_errors
        ));
    });
    super::probe::identified(
        ui.label(format!("Late blocks {}", line.late_blocks)),
        "mixer.engine.late",
    )
    .on_hover_text("Blocks in which a plugin chain missed its deadline");
    let without_rt = slots
        .iter()
        .filter(|s| s.state == SlotState::Running && !s.realtime);
    super::probe::identified(
        ui.label(format!("Helpers without RT {}", without_rt.clone().count())),
        "mixer.engine.non-rt-helpers",
    )
    .on_hover_ui(|ui| {
        ui.label("Running plugin helpers without real-time priority");
        for slot in without_rt {
            ui.label(&slot.name);
        }
    });
    super::probe::identified(
        ui.label(format!("Limiter {:.1} dB", line.limiter_db)),
        "mixer.engine.limiter",
    )
    .on_hover_text("Gain applied by the master safety limiter");
    match chains {
        Some(Chains {
            refused: Some(why), ..
        }) => {
            ui.label(RichText::new("Parallel chains off").color(theme::CHALK))
                .on_hover_text(format!(
                    "Asked for, but every chain runs on one core: {why}"
                ));
        }
        Some(Chains { cores, .. }) if !cores.is_empty() => {
            let list: Vec<String> = cores.iter().map(u16::to_string).collect();
            ui.label(format!("Chains on {} cores", cores.len()))
                .on_hover_text(format!(
                    "Plugin chains run side by side on cores {}",
                    list.join(", ")
                ));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_uses_a_decibel_scale_and_keeps_overloads_readable() {
        assert_eq!(meter_fraction(0.0), 0.0);
        assert_eq!(meter_fraction(0.0001), 0.0);
        assert!((meter_fraction(crate::audio::db_to_lin(-30.0)) - 0.5).abs() < 0.0001);
        assert_eq!(meter_fraction(1.0), 1.0);
        assert_eq!(meter_fraction(2.0), 1.0);
        assert_eq!(db_text(2.0), "6.0");
        assert_eq!(db_text(0.0), "−∞");
    }
}
