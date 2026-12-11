//! Piano roll, step and automation editors for the selected clip.

use super::{WindowState, Workspace};
use crate::model::{ClipId, TrackId};

pub(super) fn show(
    ui: &mut egui::Ui,
    _state: &mut WindowState,
    workspace: &mut Workspace,
    track: TrackId,
    clip: ClipId,
) {
    let view = workspace.handle.view();
    if let Some((owner, clip)) = view.session.project.clip(clip)
        && owner.id == track
    {
        ui.heading(&clip.name);
    }
}
