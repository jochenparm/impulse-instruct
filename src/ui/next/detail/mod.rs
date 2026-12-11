//! The selection determines which detail view appears under the center.

mod devices;
mod editors;
pub(super) use editors::Editors;

use crate::{conductor::View, model::Track};
pub(super) use devices::Devices;

use super::{Selection, Workspace, kit, state::WindowState, tokens};
use egui::{RichText, Sense, Ui, Vec2};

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
        Selection::Track(track) => workspace.devices.show(
            ui,
            &workspace.handle,
            &workspace.engine,
            track,
            frame_view,
            &mut workspace.selection,
        ),
        Selection::None => {
            ui.label("Select a clip to edit it or a track to see its devices.");
        }
    }
}

/// The two detail views of one track, then its colour. "Clip" opens the clip
/// already shown, else the one the track plays, else its first.
fn tabs(ui: &mut Ui, selection: &mut Selection, view: &View, track: &Track) {
    let shown = match *selection {
        Selection::Clip(_, clip) => Some(clip),
        _ => None,
    };
    let clip = shown
        .or_else(|| view.session.perf.active.get(&track.id).map(|a| a.clip))
        .or_else(|| track.clips.first().map(|c| c.id));
    if kit::pill(ui, "detail.devices", "Device chain", shown.is_none()).clicked() {
        *selection = Selection::Track(track.id);
    }
    let open = ui
        .add_enabled_ui(clip.is_some(), |ui| {
            kit::pill(ui, "detail.clip", "Clip", shown.is_some())
        })
        .inner;
    if open.clicked()
        && let Some(clip) = clip
    {
        *selection = Selection::Clip(track.id, clip);
    }
    let (swatch, _) = ui.allocate_exact_size(Vec2::splat(tokens::SPACE_MD), Sense::hover());
    ui.painter().rect_filled(
        swatch,
        tokens::RADIUS_MARKER,
        tokens::TRACKS[usize::from(track.color) % tokens::TRACKS.len()].1,
    );
}

/// Muted annotation text beside a heading.
fn note(ui: &mut Ui, text: impl Into<String>) -> egui::Response {
    ui.label(RichText::new(text).color(tokens::TEXT_MUTED))
}
