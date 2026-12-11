//! The selection determines which detail view appears under the center.

mod devices;
mod editors;
pub(super) use editors::Editors;

use crate::conductor::View;

use super::{Selection, Workspace, state::WindowState};

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut WindowState,
    workspace: &mut Workspace,
    frame_view: &View,
) {
    match workspace.selection {
        Selection::Clip(track, clip) => {
            editors::show(ui, state, workspace, track, clip, frame_view)
        }
        Selection::Track(track) => devices::show(ui, workspace, track),
        Selection::None => {
            ui.label("Select a clip to edit it or a track to see its devices.");
        }
    }
}
