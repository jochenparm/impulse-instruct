//! MIDI monitoring, routing and devices.

use super::Workspace;

pub(super) fn show(ui: &mut egui::Ui, _workspace: &mut Workspace) {
    ui.heading("MIDI routing and devices");
}
