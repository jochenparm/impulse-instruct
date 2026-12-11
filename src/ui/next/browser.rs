//! Browser for plugins, sounds, presets and projects.

use super::Workspace;

pub(super) fn show(ui: &mut egui::Ui, _workspace: &mut Workspace) {
    ui.heading("Browser");
}
