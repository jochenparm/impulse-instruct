//! Actions on a track header and clips that have no scene cell of their own.
use super::{Frame, Selection, cells, create, kit, named, t};
use crate::{
    command::Command,
    model::{LockTarget, Track},
};
use egui::Ui;
use std::collections::BTreeSet;

pub(super) fn show(
    ui: &mut Ui,
    frame: &Frame<'_>,
    track: &Track,
    select: &mut Option<Selection>,
    open: Option<&crate::ui::next::context::Open>,
) {
    let track_id = track.id.0;
    if !track.is_group()
        && track.frozen.is_none()
        && named(ui.button("Add clip"), &format!("track.{track_id}.clip.add")).clicked()
    {
        frame.create_clip(track, create::Destination::Unassigned, open);
        ui.close();
    }
    if let Some(target) = frame.project.track(track.id)
        && open.is_none_or(|o| o.matches(frame.project))
    {
        super::super::freeze::menu(ui, frame.view, target, &format!("track.{track_id}"));
    }
    cells::lock(
        ui,
        frame,
        LockTarget::Track(track.id),
        &format!("track.{track_id}.lock"),
        open,
    );
    let colors = ui.menu_button("Track colour", |ui| {
        egui::Grid::new(("track-colours", track.id)).show(ui, |ui| {
            for (index, &(name, color)) in t::TRACKS.iter().enumerate() {
                let id = format!("track.{track_id}.color.{index}");
                if kit::track_chip(ui, &id, name, color, index == usize::from(track.color))
                    .clicked()
                {
                    frame.menu_edit(
                        open,
                        "Change track colour",
                        Command::SetTrackColor {
                            track: track.id,
                            color: index as u8,
                        },
                    );
                    ui.close();
                }
                if index % 3 == 2 {
                    ui.end_row();
                }
            }
        });
    });
    named(colors.response, &format!("track.{track_id}.color"));

    let assigned: BTreeSet<_> = frame
        .project
        .scenes
        .iter()
        .filter_map(|s| s.clips.get(&track.id).copied())
        .collect();
    for clip in &track.clips {
        ui.horizontal(|ui| {
            let id = clip.id.0;
            if named(ui.button(&clip.name), &format!("clip.{id}.select")).clicked() {
                *select = Some(Selection::Clip(track.id, clip.id));
                ui.close();
            }
            if !assigned.contains(&clip.id) {
                if named(ui.button("Launch"), &format!("clip.{id}.launch")).clicked() {
                    frame.launch_at("Launch clip", Command::LaunchClip { clip: clip.id }, open);
                    ui.close();
                }
                cells::lock(
                    ui,
                    frame,
                    LockTarget::Clip(clip.id),
                    &format!("clip.{id}.lock"),
                    open,
                );
                if track.frozen.is_none()
                    && named(ui.button("Remove"), &format!("clip.{id}.remove")).clicked()
                {
                    frame.menu_edit(open, "Remove clip", Command::RemoveClip { clip: clip.id });
                    ui.close();
                }
            }
        });
    }
    if named(
        ui.button(if track.is_group() {
            "Remove group and its devices, keep tracks"
        } else {
            "Remove track"
        }),
        &format!("track.{track_id}.remove"),
    )
    .clicked()
    {
        frame.menu_edit(
            open,
            "Remove track",
            Command::RemoveTrack { track: track.id },
        );
        ui.close();
    }
}
