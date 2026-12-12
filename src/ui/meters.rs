use egui::Ui;

use crate::engine::device::Chains;
use crate::engine::meter::EngineLine;
use crate::engine::supervisor::{SlotState, StripInfo};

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
            ui.colored_label(ui.visuals().warn_fg_color, "Parallel chains off")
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
