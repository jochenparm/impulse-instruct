//! The selection determines which detail view appears under the center.

mod devices;
mod editors;
pub(super) use editors::Editors;

use crate::{
    conductor::View,
    model::{ClipId, Track},
};
pub(super) use devices::Devices;

use super::{Selection, Workspace, kit, state::WindowState, tokens};
use egui::{RichText, Sense, Ui, Vec2};

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut WindowState,
    workspace: &mut Workspace,
    frame_view: &View,
) {
    match workspace.selection.focus {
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

/// The clip "Clip" opens: the one shown, else the one the track plays at
/// `tick`, else its first.
fn tab_clip(selection: Selection, view: &View, track: &Track, tick: f64) -> Option<ClipId> {
    match selection {
        Selection::Clip(_, clip) => Some(clip),
        _ => view
            .active_at(track.id, tick.max(0.0) as u64)
            .map(|a| a.clip)
            .or_else(|| track.clips.first().map(|c| c.id)),
    }
}

/// The two detail views of one track at `tick`, then its colour.
fn tabs(
    ui: &mut Ui,
    selection: &mut super::selection::EditSelection,
    view: &View,
    track: &Track,
    tick: f64,
) {
    let shown = matches!(selection.focus, Selection::Clip(..));
    let clip = tab_clip(selection.focus, view, track, tick);
    let (open, devices) = egui::Frame::new()
        .fill(tokens::GROUND)
        .corner_radius(tokens::RADIUS_PILL)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SPACE_XS;
            let open = ui
                .add_enabled_ui(clip.is_some(), |ui| {
                    kit::pill(ui, "detail.clip", "Clip", shown)
                })
                .inner;
            let devices = kit::pill(ui, "detail.devices", "Devices", !shown);
            (open, devices)
        })
        .inner;
    if devices.clicked() {
        selection.track(track.id);
    }
    if open.clicked()
        && let Some(clip) = clip
    {
        selection.cell(
            super::selection::Cell {
                track: track.id,
                clip,
                scene: None,
            },
            false,
        );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{At, Author, Command, Session, Transaction},
        model::TrackId,
    };

    #[test]
    fn the_clip_tab_opens_what_the_timeline_plays() {
        let (handle, _ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
        let clip = |name: &str| Command::AddClip {
            track: TrackId(0),
            name: Some(name.into()),
            bars: Some(1),
            notes: None,
            launch: None,
        };
        let add = |cmds| {
            handle
                .submit(Transaction {
                    author: Author::User,
                    at: At::Now,
                    label: "Arrange".into(),
                    cmds,
                })
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        add(vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            clip("A"),
            clip("B"),
        ]);
        let view = handle.view();
        let track = view.session.project.track(TrackId(0)).unwrap().clone();
        let [a, b] = [0, 1].map(|i| track.clips[i].id);
        add(vec![
            Command::PlaceClip {
                clip: b,
                start: 0,
                len: 3840,
                offset: None,
            },
            Command::PlayTimeline,
        ]);
        let view = handle.view();
        let start = view.session.perf.song.as_ref().unwrap().start as f64;
        let tab = |selection| tab_clip(selection, &view, &track, start + 1.0);
        assert_eq!(tab(Selection::Track(track.id)), Some(b));
        assert_eq!(
            tab(Selection::Clip(track.id, a)),
            Some(a),
            "a shown clip stays"
        );
    }
}
