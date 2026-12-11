//! Track arrangement and tempo events.

use super::{Workspace, state::WindowState};

pub(super) fn show(ui: &mut egui::Ui, _state: &mut WindowState, _workspace: &mut Workspace) {
    ui.heading("Arrangement");
}
