//! Instrument, effects and modulators for the selected track.

use super::Workspace;
use crate::model::TrackId;

pub(super) fn show(ui: &mut egui::Ui, workspace: &mut Workspace, track: TrackId) {
    let view = workspace.handle.view();
    if let Some(track) = view.session.project.track(track) {
        ui.heading(format!("{} devices", track.name));
    }
}
