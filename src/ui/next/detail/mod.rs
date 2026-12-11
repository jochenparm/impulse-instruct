//! The selection determines which detail view appears under the center.

mod devices;
mod editors;
pub(super) use editors::Editors;

use super::{Selection, Workspace, state::WindowState};

pub(super) fn show(ui: &mut egui::Ui, state: &mut WindowState, workspace: &mut Workspace) {
    match workspace.selection {
        Selection::Clip(track, clip) => editors::show(ui, state, workspace, track, clip),
        Selection::Track(track) => devices::show(ui, workspace, track),
        Selection::None => {
            ui.label("Select a clip to edit it or a track to see its devices.");
        }
    }
}
