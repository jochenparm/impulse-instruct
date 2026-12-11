//! Presentation of the MIDI panels shared by the two shells.
use super::{next::kit, probe, widgets};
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

    pub fn button(self, ui: &mut Ui, id: &str, name: &str) -> Response {
        match self {
            Self::Classic => probe::identified(ui.small_button(name), id),
            Self::Studio => kit::button(ui, id, name),
        }
    }
}
