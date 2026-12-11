//! MIDI monitoring, routing and devices.

use super::Workspace;

pub(super) fn show(ui: &mut egui::Ui, workspace: &mut Workspace) {
    ui.heading("MIDI routing and devices");
    if super::kit::button(ui, "studio.gallery", "Component gallery").clicked() {
        workspace.gallery.open = true;
    }
}
