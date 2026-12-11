//! Clip launcher. The grid scrolls in two dimensions. Its row labels, track
//! headers and channel strips follow just the axis they share with the cells.
mod cells;
mod song;
mod strips;

use super::{
    Selection, Workspace, kit,
    state::{DragPayload, WindowState},
    tokens as t,
};
use crate::{
    agent::jam::Sections,
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    model::{Clip, ClipId, Project, Scene, SceneId, Track, TrackId},
    ui::probe,
};
use egui::{Align, Color32, Id, Layout, Rect, Response, ScrollArea, Ui, UiBuilder, pos2, vec2};
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{Arc, Weak},
};

#[derive(Clone, Default)]
struct State {
    epoch: u64,
    immediate: bool,
    rename: Option<(SceneId, String)>,
    cache: cells::Cache,
    edits: strips::Edits,
}

struct Frame<'a> {
    view: &'a View,
    project: &'a Project,
    tick: u64,
    playing: bool,
    sections: Option<Sections>,
    owners: BTreeMap<String, String>,
    handle: &'a Handle,
    at: At,
}

impl Frame<'_> {
    fn launch(&self, label: &str, cmd: Command) {
        let mut cmds = vec![cmd];
        if !self.playing && matches!(cmds[0], Command::LaunchClip { .. }) {
            cmds.push(Command::Play);
        }
        self.handle.send(Transaction {
            author: Author::User,
            label: label.into(),
            at: self.at,
            cmds,
        });
    }
    fn bar(&self) -> u64 {
        u64::from(self.project.tempo.bar_ticks())
    }
    fn current_slot(&self) -> Option<usize> {
        let song = self.view.session.perf.song.as_ref()?;
        (self.playing && !song.timeline && self.tick >= song.start)
            .then(|| {
                self.project
                    .song
                    .slot_at((self.tick - song.start) / self.bar())
            })
            .flatten()
    }
}

fn child(ui: &mut Ui, id: impl egui::AsIdSalt, rect: Rect, clip: Rect) -> Ui {
    let mut part = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    part.set_clip_rect(ui.clip_rect().intersect(clip).intersect(rect));
    part
}
fn named(response: Response, id: &str) -> Response {
    probe::identify(&response, id);
    response
}
fn color(track: &Track) -> Color32 {
    t::TRACKS[usize::from(track.color)].1
}

/// Track and scene indices intersecting the viewport (exclusive upper edge).
fn visible(offset: f32, span: f32, pitch: f32, count: usize) -> Range<usize> {
    (offset / pitch).floor().max(0.0) as usize
        ..(((offset + span) / pitch).ceil() as usize).min(count)
}

pub(super) fn show(ui: &mut Ui, window: &mut WindowState, workspace: &mut Workspace) {
    let view = workspace.handle.view();
    let (playing, tick) = workspace.handle.clock();
    let project = view.project_at(tick);
    let id = Id::unique("scenes.view.state");
    let mut state: State = ui.data_mut(|d| d.remove_temp(id)).unwrap_or_default();
    if state.epoch != view.epoch() {
        state = State {
            epoch: view.epoch(),
            ..State::default()
        };
    }
    state.cache.refresh(&view, project);
    let (sections, owners) = workspace.agent.status(|s| {
        let owners = project
            .tracks
            .iter()
            .filter_map(|t| t.owner.as_ref())
            .map(|name| {
                (
                    name.clone(),
                    format!("{:?}", s.activity(name)).to_lowercase(),
                )
            })
            .collect();
        (s.sections.clone(), owners)
    });
    let handle = &workspace.handle;
    ui.horizontal_wrapped(|ui| {
        let q = if state.immediate { "Now" } else { "Next bar" };
        let picker = egui::ComboBox::from_id_salt("clip.quantization")
            .selected_text(format!("Clip launch · {q}"))
            .show_ui(ui, |ui| {
                for (now, label) in [(true, "Now"), (false, "Next bar")] {
                    let r = ui.selectable_value(&mut state.immediate, now, label);
                    named(
                        r,
                        &format!("scenes.quantize.{}", if now { "now" } else { "bar" }),
                    );
                }
            });
        named(picker.response, "scenes.quantize");
        if kit::button(ui, "scene.add", "Add scene").clicked() {
            handle.user(
                "Add scene",
                Command::AddScene {
                    name: format!("Scene {}", project.scenes.len() + 1),
                },
            );
        }
        if kit::button(ui, "track.add", "Add track").clicked() {
            handle.user(
                "Add track",
                Command::AddTrack {
                    name: format!("Track {}", project.tracks.len() + 1),
                    role: None,
                },
            );
        }
        let song = ui.menu_button("Song chain", |ui| {
            song::menu(ui, project, &view, playing, tick as u64, handle)
        });
        named(song.response, "song.chain");
    });
    let frame = Frame {
        view: &view,
        project,
        playing,
        tick: tick as u64,
        sections,
        owners,
        handle,
        at: if state.immediate {
            At::Now
        } else {
            At::NextBar
        },
    };
    let avail = ui.available_rect_before_wrap();
    let label_width = t::SCENE_LABEL_WIDTH.min(avail.width() * 0.38);
    let split = avail.left() + label_width;
    let top = (avail.top() + t::SPACE_XXL).min(avail.bottom());
    // On small windows keep a row accessible. Strips scroll internally if needed.
    let strip_height = (t::METER_LENGTH + t::ROW_HEIGHT + t::SPACE_XXXL * 2.0)
        .min((avail.bottom() - top - t::CLIP_HEIGHT - t::SPACE_SM).max(t::ROW_HEIGHT));
    let bottom = (avail.bottom() - strip_height).max(top);
    let body = Rect::from_min_max(pos2(split, top), pos2(avail.right(), bottom));
    if !body.is_positive() {
        return;
    }
    let n = project.tracks.len();
    let pitch = t::CLIP_WIDTH.max(body.width() / n.max(1) as f32);
    let row = t::CLIP_HEIGHT + t::SPACE_XS;
    let mut content = child(ui, "cells", body, body);
    let mut select = None;
    let scrolled = ScrollArea::both()
        .id_salt(("clips", view.epoch()))
        .auto_shrink([false, false])
        .show_viewport(&mut content, |ui, viewport| {
            let origin = ui.max_rect().min;
            ui.set_min_size(vec2(pitch * n as f32, row * project.scenes.len() as f32));
            let tracks = visible(viewport.left(), viewport.width(), pitch, n);
            let rows = visible(viewport.top(), viewport.height(), row, project.scenes.len());
            for ri in rows.clone() {
                let scene = &project.scenes[ri];
                for ti in tracks.clone() {
                    let track = &project.tracks[ti];
                    let rect = Rect::from_min_size(
                        origin + vec2(ti as f32 * pitch, ri as f32 * row),
                        vec2(pitch - t::SPACE_XS, t::CLIP_HEIGHT),
                    );
                    if ui.is_rect_visible(rect)
                        && let Some(s) = cells::draw(
                            ui,
                            rect,
                            scene,
                            track,
                            &frame,
                            &mut state.cache,
                            workspace.selection,
                        )
                    {
                        select = Some(s);
                    }
                }
            }
            (origin, rows, tracks)
        });
    let (origin, rows, tracks) = scrolled.inner;
    let labels = Rect::from_min_max(pos2(avail.left(), top), pos2(split, bottom));
    for ri in rows {
        let scene = &project.scenes[ri];
        let rect = Rect::from_min_size(
            pos2(avail.left(), origin.y + ri as f32 * row),
            vec2(label_width - t::SPACE_XS, t::CLIP_HEIGHT),
        );
        let mut part = child(ui, ("row", scene.id), rect, labels);
        cells::scene_label(&mut part, rect, scene, &frame, &mut state.rename);
    }
    let footer = Rect::from_min_max(pos2(avail.left(), bottom), avail.max);
    let levels = workspace
        .engine
        .supervisor
        .as_ref()
        .map(|s| s.levels())
        .unwrap_or_default();
    let master = Rect::from_min_max(footer.min, pos2(split - t::SPACE_XS, footer.bottom()));
    strips::show(
        &mut child(ui, "master", master, footer),
        master,
        None,
        &frame,
        &levels,
        &workspace.engine,
        &mut state.edits,
    );
    let right = Rect::from_min_max(pos2(split, avail.top()), avail.max);
    for ti in tracks {
        let track = &project.tracks[ti];
        let x = origin.x + ti as f32 * pitch;
        let heading = Rect::from_min_max(pos2(x, avail.top()), pos2(x + pitch - t::SPACE_XS, top));
        let mut header = child(ui, ("header", track.id), heading, right);
        let chip = kit::track_chip(
            &mut header,
            &format!("track.{}.select", track.id.0),
            &track.name,
            color(track),
            matches!(workspace.selection,Selection::Track(id)|Selection::Clip(id,_) if id==track.id),
        );
        chip.dnd_set_drag_payload(DragPayload::Track(track.id));
        if chip.clicked() {
            select = Some(Selection::Track(track.id));
        }
        let rect = Rect::from_min_max(
            pos2(x, bottom),
            pos2(x + pitch - t::SPACE_XS, avail.bottom()),
        );
        if strips::show(
            &mut child(ui, ("strip", track.id), rect, right),
            rect,
            Some(track),
            &frame,
            &levels,
            &workspace.engine,
            &mut state.edits,
        ) {
            select = Some(Selection::Track(track.id));
        }
    }
    if let Some(selected) = select {
        workspace.selection = selected;
        window.detail = true;
    }
    ui.advance_cursor_after_rect(avail);
    ui.data_mut(|d| d.insert_temp(id, state));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn viewport_edges_exclude_outside_rows_and_columns() {
        assert_eq!(visible(60.0, 120.0, 60.0, 64), 1..3);
        assert_eq!(visible(59.5, 120.0, 60.0, 64), 0..3);
        assert_eq!(visible(31.0 * 150.0, 300.0, 150.0, 32), 31..32);
        assert_eq!(visible(0.0, 300.0, 150.0, 0), 0..0);
    }
}
