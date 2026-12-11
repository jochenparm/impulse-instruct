//! Presentation of routing and device controls shared by the two shells.
use super::{
    next::{kit, tokens},
    probe, widgets,
};
use crate::midi::router::PortInfo;
use egui::{Response, Ui};

#[derive(Clone, Copy)]
pub(super) enum MidiPanel {
    Classic,
    Studio,
}

impl MidiPanel {
    pub fn heading(self, ui: &mut Ui, title: &str) {
        match self {
            Self::Classic => widgets::section_header(ui, &title.to_ascii_uppercase()),
            Self::Studio => {
                ui.heading(title);
            }
        }
    }

    pub fn activity_light(self, ui: &mut Ui, active: bool) {
        match self {
            Self::Classic => widgets::led(ui, active),
            Self::Studio => {
                let (mark, color, label) = if active {
                    ("●", tokens::METER_SAFE, "Active")
                } else {
                    ("○", tokens::TEXT_MUTED, "Inactive")
                };
                ui.label(egui::RichText::new(mark).size(tokens::CAPTION).color(color))
                    .accessible_name(label);
            }
        }
    }

    pub fn button(self, ui: &mut Ui, id: &str, name: &str) -> Response {
        match self {
            Self::Classic => probe::identified(ui.small_button(name), id),
            Self::Studio => kit::button(ui, id, name),
        }
    }
}

pub(super) fn output_choice(ports: &[PortInfo], port: &PortInfo) -> (String, String) {
    let outputs = ports.iter().filter(|p| p.output);
    let duplicate = outputs
        .clone()
        .any(|p| p.addr() != port.addr() && p.name.eq_ignore_ascii_case(&port.name));
    if duplicate || crate::midi::router::find(outputs, &port.name) != Some(port.addr()) {
        let address = format!("{}:{}", port.client, port.port);
        (format!("{} ({address})", port.name), address)
    } else {
        (port.name.clone(), port.name.clone())
    }
}
