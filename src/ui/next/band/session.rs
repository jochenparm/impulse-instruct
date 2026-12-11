use egui::{RichText, Sense, Ui, pos2};

use super::{card, kit, line, tokens};
use crate::{
    agent::{
        self,
        jam::{Adjustment, Sections},
    },
    conductor,
    ui::probe,
};

pub(super) fn show(
    ui: &mut Ui,
    handle: &conductor::Handle,
    agent: &agent::Handle,
    view: &conductor::View,
    running: bool,
    heat: f32,
    sections: Option<&Sections>,
) {
    card(ui, false, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Jam").strong());
            line(
                ui,
                "band.jam.state",
                if running { "Running" } else { "Stopped" },
            );
            if kit::pill(
                ui,
                "band.jam",
                if running { "Stop jam" } else { "Start jam" },
                running,
            )
            .clicked()
                && handle.view().epoch() == view.epoch()
            {
                agent.jam_in(view.epoch(), !running);
            }
        });
        let project = &view.session.project;
        if let Some(section) = sections.filter(|_| running) {
            let current = section
                .current
                .and_then(|id| project.scene(id))
                .map(|s| s.name.as_str());
            let next = section
                .next
                .and_then(|id| project.scene(id))
                .map(|s| s.name.as_str());
            ui.columns(2, |cols| {
                cols[0].weak("Now");
                line(
                    &mut cols[0],
                    "band.jam.current",
                    RichText::new(current.unwrap_or("Opening")).strong(),
                );
                cols[1].weak("Next");
                line(
                    &mut cols[1],
                    "band.jam.next",
                    RichText::new(next.unwrap_or("Planning")).strong(),
                );
                let landing = if section.held {
                    "Held".into()
                } else {
                    format!("At bar {}", section.switch_bar.saturating_add(1))
                };
                line(
                    &mut cols[1],
                    "band.jam.landing",
                    RichText::new(landing).small().color(tokens::TEXT_MUTED),
                );
            });
            let bar = (handle.clock().1 / f64::from(project.tempo.bar_ticks())) as u32;
            let position = bar.saturating_sub(section.start_bar).saturating_add(1);
            let length = section.switch_bar.saturating_sub(section.start_bar).max(1);
            let text = if section.held {
                format!("Held · bar {position}")
            } else {
                format!("Bar {} of {length}", position.min(length))
            };
            line(
                ui,
                "band.jam.progress",
                RichText::new(text).monospace().small(),
            );
            if !section.held {
                segments(ui, position.min(length), length);
            }
            let owed = if !section.owed.is_empty() {
                format!("Waiting for {}", section.owed.join(", "))
            } else if next.is_some() {
                "All parts ready".into()
            } else {
                "Preparing the next section".into()
            };
            line(
                ui,
                "band.jam.owed",
                RichText::new(owed).color(tokens::AGENT_TEXT),
            );
        }
        let mut percent = (heat * 100.0).round();
        ui.horizontal_wrapped(|ui| {
            ui.label("Heat");
            ui.spacing_mut().slider_width = (ui.available_width() - tokens::SPACE_XXXL)
                .clamp(tokens::SPACE_XL, tokens::METER_LENGTH);
            let response = ui
                .add(
                    egui::Slider::new(&mut percent, 0.0..=100.0)
                        .step_by(1.0)
                        .show_value(false),
                )
                .accessible_name("Heat");
            probe::identify(&response, "band.heat");
            if response.changed() && handle.view().epoch() == view.epoch() {
                agent.set_heat(percent / 100.0);
            }
            line(
                ui,
                "band.heat.value",
                RichText::new(format!("{percent:.0} %")).monospace().small(),
            );
        });
        let section = sections.filter(|s| running && s.can_adjust);
        let held = sections.is_some_and(|s| s.held);
        ui.horizontal_wrapped(|ui| {
            let extend = ui
                .add_enabled_ui(section.is_some() && !held, |ui| {
                    kit::button(ui, "band.jam.extend", "Extend 4 bars")
                })
                .inner;
            if extend.clicked()
                && let Some(s) = section
            {
                agent.adjust_section(view.epoch(), s.start_bar, Adjustment::Extend);
            }
            let hold = ui
                .add_enabled_ui(section.is_some(), |ui| {
                    kit::pill(
                        ui,
                        "band.jam.hold",
                        if held { "Release hold" } else { "Hold section" },
                        held,
                    )
                })
                .inner;
            if hold.clicked()
                && let Some(s) = section
            {
                agent.adjust_section(view.epoch(), s.start_bar, Adjustment::Hold(!held));
            }
        });
    });
}

fn segments(ui: &mut Ui, current: u32, length: u32) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), tokens::SPACE_SM),
        Sense::hover(),
    );
    // On a very long section each segment represents several bars.
    let count = length.min((rect.width() / tokens::SPACE_SM).max(1.0) as u32);
    let stride = rect.width() / count as f32;
    let active = u64::from(current - 1) * u64::from(count) / u64::from(length);
    for index in 0..count {
        let start = rect.left() + index as f32 * stride;
        let color = match u64::from(index).cmp(&active) {
            std::cmp::Ordering::Less => tokens::AGENT,
            std::cmp::Ordering::Equal => tokens::TEXT,
            std::cmp::Ordering::Greater => tokens::CONTROL,
        };
        let segment = egui::Rect::from_min_max(
            pos2(start, rect.top()),
            pos2(start + (stride - tokens::HAIRLINE).max(0.0), rect.bottom()),
        );
        ui.painter()
            .rect_filled(segment, tokens::RADIUS_MARKER, color);
    }
}
