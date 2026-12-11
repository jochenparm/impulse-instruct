//! The arrangement shares the conductor's clip ids with Scenes and the detail editor.
mod controls;
mod geometry;
mod lanes;
#[cfg(test)]
mod tests;

use super::{
    Selection, Workspace, kit,
    state::{DragPayload, WindowState, ZOOM},
    tokens::*,
};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Done, Handle, Upcoming, View},
    model::{Clip, LoopRegion, Placement, Project, Track, TrackId},
    ui::{bounce::Export, midi_file::Files, probe},
};
use egui::{
    Align2, FontId, Painter, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2,
    vec2,
};
use geometry::{Axis, Edit};
use lanes::LaneFrame;

pub(super) struct Timeline {
    first: f64,
    grid: Grid,
    cursor: u32,
    len: u32,
    selected: Option<(TrackId, Placement)>,
    drag: Option<Drag>,
    loop_anchor: Option<u32>,
    loop_region: LoopRegion,
    section_bars: u16,
    tempo_bar: u32,
    bpm: f64,
    files: Files,
    export: Export,
    message: String,
    changes: Vec<crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            first: 0.0,
            grid: Grid::Bar,
            cursor: 0,
            len: crate::model::PPQ * 4,
            selected: None,
            drag: None,
            loop_anchor: None,
            loop_region: LoopRegion {
                start: 0,
                end: crate::model::PPQ * 4,
            },
            section_bars: 1,
            tempo_bar: 2,
            bpm: 120.0,
            files: Files::default(),
            export: Export::default(),
            message: String::new(),
            changes: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Grid {
    Bar,
    Beat,
    Sixteenth,
    Off,
}

impl Grid {
    fn ticks(self, bar: u32, beats: u8) -> u32 {
        match self {
            Self::Bar => bar,
            Self::Beat => bar / u32::from(beats),
            Self::Sixteenth => crate::model::PPQ / 4,
            Self::Off => 1,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Bar => "Bar",
            Self::Beat => "Beat",
            Self::Sixteenth => "1/16",
            Self::Off => "Off",
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    widget: egui::Id,
    track: TrackId,
    original: Placement,
    edit: Edit,
    origin: f32,
}

pub(super) fn show(
    ui: &mut Ui,
    state: &mut WindowState,
    workspace: &mut Workspace,
    view: &std::sync::Arc<View>,
) {
    let Workspace {
        handle,
        engine,
        selection,
        timeline,
        ..
    } = workspace;
    let tick = handle.clock().1.max(0.0);
    // The conductor prepares the next session just before its audible bar.
    let project = view.project_at(tick);
    timeline.retain_drag(project, ui.ctx());
    let playhead = view.timeline_position(tick as u64);
    timeline.changes.retain(|reply| match reply.try_recv() {
        Ok(Ok(done)) => {
            if let Some(crate::command::Created::Track(track)) = done.created.first() {
                *selection = Selection::Track(*track);
                state.detail = true;
            }
            false
        }
        Ok(Err(err)) => {
            timeline.message = err.to_string();
            false
        }
        Err(crossbeam_channel::TryRecvError::Empty) => true,
        _ => false,
    });
    if timeline.selected.is_some_and(|(t, p)| {
        !matches!(*selection,Selection::Clip(track,id) if track==t && id==p.clip)
            || (timeline.changes.is_empty()
                && view
                    .session
                    .project
                    .track(t)
                    .is_none_or(|track| !track.timeline.contains(&p)))
    }) {
        timeline.selected = None;
    }

    egui::ScrollArea::vertical()
        .id_salt("timeline.content")
        .show(ui, |ui| {
            timeline.toolbar(ui, state, handle, view, *selection);
            if !timeline.message.is_empty() {
                ui.colored_label(METER_HOT, &timeline.message);
            }
            let bar = project.tempo.bar_ticks();
            let labels = TIMELINE_LABEL_WIDTH.min(ui.available_width() / 3.0);
            let available = ui.available_rect_before_wrap();
            let lanes = Rect::from_min_max(
                pos2(available.left() + labels, available.top()),
                available.max,
            );
            let mut axis = Axis::new(timeline.first, state.timeline_zoom, bar, lanes);
            if let Some(pos) = ui
                .ctx()
                .pointer_hover_pos()
                .filter(|pos| lanes.intersect(ui.clip_rect()).contains(*pos))
                && !ui.input(|i| i.pointer.any_down())
            {
                let (zoom, pan) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta.x));
                if zoom != 1.0 {
                    state.timeline_zoom =
                        (state.timeline_zoom * zoom).clamp(*ZOOM.start(), *ZOOM.end());
                    let span = Axis::new(0.0, state.timeline_zoom, bar, lanes).span;
                    timeline.first = axis.zoom_at(pos.x, span);
                } else if pan != 0.0 {
                    timeline.first = axis.first - axis.delta(pan);
                }
                axis = Axis::new(timeline.first, state.timeline_zoom, bar, lanes);
            }
            timeline.first = axis.first;
            timeline.overview(ui, axis, project);
            let (_, sections) = row(ui, labels, "Sections", ROW_HEIGHT);
            let mut start = 0_u64;
            for (index, slot) in project.song.slots.iter().enumerate() {
                let end = start.saturating_add(u64::from(slot.bars) * u64::from(bar));
                if let Some(scene) = project.scene(slot.scene)
                    && let Some(r) = interval(axis, sections, start as f64, end as f64)
                {
                    ui.painter().rect_filled(r, RADIUS_SMALL, CONTROL);
                    label(ui.painter(), r, &scene.name, TEXT);
                    marker(
                        ui,
                        &format!("timeline.section.slot.{index}"),
                        &scene.name,
                        r,
                    );
                }
                start = end;
            }
            let (_, ruler) = row(ui, labels, "Bars", BODY + SPACE_MD);
            timeline.ruler(ui, axis, ruler, project, handle);
            let (_, tempo) = row(ui, labels, "Tempo", ROW_HEIGHT);
            let mut changes = std::iter::once((0, project.tempo.bpm))
                .chain(project.tempo_changes.iter().map(|t| (t.tick, t.bpm)))
                .peekable();
            while let Some((tick, bpm)) = changes.next() {
                let end = changes.peek().map_or(u32::MAX, |(t, _)| *t);
                if let Some(r) = interval(axis, tempo, f64::from(tick), f64::from(end)) {
                    let painter = ui.painter_at(r);
                    let baseline = r.bottom() - SPACE_XS;
                    painter.hline(r.x_range(), baseline, Stroke::new(HAIRLINE, TEXT_MUTED));
                    if tick > 0 && axis.x(f64::from(tick)) >= tempo.left() {
                        painter.vline(
                            r.left() + HAIRLINE,
                            r.y_range(),
                            Stroke::new(HAIRLINE, TEXT_MUTED),
                        );
                    }
                    let text = format!("{bpm:.1} BPM");
                    number(&painter, r, &text, TEXT_MUTED);
                    marker(ui, &format!("timeline.tempo.marker.{tick}"), &text, r);
                }
            }
            let upcoming = view
                .upcoming
                .as_ref()
                .filter(|u| tick < u.landing_bar as f64);
            let agent_preview =
                upcoming.is_some_and(|u| u.authors.iter().any(|a| matches!(a, Author::Agent(_))));
            if let Some(upcoming) = upcoming {
                let who = upcoming
                    .authors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let landing = upcoming.landing_bar;
                let remaining =
                    super::preview::countdown(landing - tick as u64, bar, project.tempo.num);
                let label = format!(
                    "{who} · bar {} · in {remaining}",
                    landing / u64::from(bar) + 1
                );
                if agent_preview {
                    kit::agent_badge(ui, "timeline.upcoming", &label);
                } else {
                    probe::identify(&ui.label(label), "timeline.upcoming");
                }
            }
            let frame = LaneFrame {
                view,
                upcoming,
                handle,
                bar,
                grid: timeline.grid.ticks(bar, project.tempo.num),
                agent_preview,
            };
            for track in &project.tracks {
                let (head, lane) = row(ui, labels, "", CLIP_HEIGHT);
                let name = ui.interact(
                    head,
                    ui.scope_id().with(("timeline.track", track.id)),
                    Sense::click(),
                );
                named(&name, &format!("track.{}.select", track.id.0), &track.name);
                super::receive_track_plugin(&name, project, track.id, engine, handle);
                if name.clicked() {
                    state.detail = true;
                    *selection = Selection::Track(track.id);
                    timeline.selected = None;
                }
                let color = TRACKS[usize::from(track.color)].1;
                let swatch = Rect::from_min_size(
                    head.left_center() - (egui::Vec2::Y * SPACE_SM),
                    vec2(SPACE_XS, SPACE_LG),
                );
                ui.painter().rect_filled(swatch, RADIUS_MARKER, color);
                label(
                    ui.painter(),
                    head.shrink2(egui::Vec2::X * SPACE_SM),
                    &track.name,
                    TEXT,
                );
                state.detail |=
                    timeline.lane(ui, Axis { rect: lane, ..axis }, track, &frame, selection);
                let painter = ui.painter_at(lane);
                painter.vline(
                    axis.x(f64::from(timeline.cursor)),
                    lane.y_range(),
                    Stroke::new(HAIRLINE, TEXT_MUTED),
                );
                if let Some(tick) = playhead {
                    painter.vline(
                        axis.x(tick as f64),
                        lane.y_range(),
                        Stroke::new(STROKE_WIDTH, TEXT),
                    );
                }
                if view
                    .session
                    .perf
                    .song
                    .as_ref()
                    .is_some_and(|s| s.timeline && s.overrides.contains(&track.id))
                    && kit::button(
                        ui,
                        &format!("timeline.track.{}.rejoin", track.id.0),
                        "Back to timeline",
                    )
                    .clicked()
                {
                    handle.user(
                        "Back to timeline",
                        Command::BackToTimeline { track: track.id },
                    );
                }
            }
            if let Some(upcoming) = upcoming {
                for track in upcoming
                    .project
                    .tracks
                    .iter()
                    .filter(|t| project.track(t.id).is_none())
                {
                    let (_, r) = row(ui, labels, &track.name, CLIP_HEIGHT);
                    lanes::preview(
                        ui,
                        Axis { rect: r, ..axis },
                        track,
                        None,
                        frame.preview_color(track),
                    );
                }
            }
            timeline.files.show(ui, handle, view);
            timeline.export.show(ui, &view.session, engine);
        });
}

fn row(ui: &mut Ui, labels: f32, name: &str, height: f32) -> (Rect, Rect) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let mut lane = row;
    lane.min.x += labels;
    let mut head = row;
    head.max.x = lane.left();
    ui.painter().rect_filled(lane, RADIUS_SMALL, PANEL);
    if !name.is_empty() {
        label(ui.painter(), head, name, TEXT_MUTED);
    }
    (head, lane)
}

fn label(painter: &Painter, rect: Rect, text: &str, color: egui::Color32) {
    painter
        .with_clip_rect(painter.clip_rect().intersect(rect))
        .text(
            rect.left_center() + (egui::Vec2::X * SPACE_XS),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(BODY),
            color,
        );
}
fn number(painter: &Painter, rect: Rect, text: &str, color: egui::Color32) {
    painter
        .with_clip_rect(painter.clip_rect().intersect(rect))
        .text(
            rect.left_center() + (egui::Vec2::X * SPACE_XS),
            Align2::LEFT_CENTER,
            text,
            FontId::monospace(CAPTION),
            color,
        );
}

fn marker(ui: &Ui, id: &str, name: &str, rect: Rect) {
    let item = ui.interact(rect, ui.scope_id().with(id), Sense::hover());
    item.widget_info(|| WidgetInfo::labeled(Role::Label, true, name));
    probe::identify(&item, id);
}

fn named(r: &Response, id: &str, name: &str) {
    r.widget_info(|| WidgetInfo::labeled(Role::Button, r.enabled(), name));
    probe::identify(r, id);
}

fn interval(axis: Axis, row: Rect, start: f64, end: f64) -> Option<Rect> {
    let rect = Rect::from_min_max(
        pos2(axis.x(start), row.top()),
        pos2(axis.x(end), row.bottom()),
    )
    .intersect(row);
    rect.is_positive().then_some(rect)
}

fn grid_lines(axis: Axis, bar: u32) -> impl Iterator<Item = (u32, f32)> {
    let first = (axis.first / f64::from(bar)).floor() as u32;
    let last = ((axis.first + axis.span) / f64::from(bar)).ceil() as u32;
    (first..=last).map(move |b| (b, axis.x(f64::from(b) * f64::from(bar))))
}

impl Timeline {
    pub(super) fn open_midi_files(&mut self) {
        self.files.reveal();
    }

    fn overview(&mut self, ui: &mut Ui, axis: Axis, project: &Project) {
        let (r, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), ROW_HEIGHT),
            Sense::click_and_drag(),
        );
        named(&response, "timeline.overview", "Arrangement overview");
        let bar = project.tempo.bar_ticks();
        let end = f64::from(project.timeline_end())
            .max((project.song.bars() * u64::from(bar)) as f64)
            .max(project.loop_region.map_or(0.0, |r| f64::from(r.end)))
            .max(
                project
                    .tempo_changes
                    .last()
                    .map_or(0.0, |c| f64::from(c.tick)),
            )
            .max(axis.first + axis.span)
            .max(f64::from(bar) * 16.0);
        let all = Axis {
            first: 0.0,
            span: end,
            rect: r,
        };
        let paint = ui.painter_at(r);
        paint.rect_filled(r, RADIUS_SMALL, RAISED);
        let h = r.height() / project.tracks.len().max(1) as f32;
        for (i, t) in project.tracks.iter().enumerate() {
            let y = r.top() + (i as f32 + 0.5) * h;
            for p in &t.timeline {
                paint.hline(
                    all.x(f64::from(p.start))..=all.x(f64::from(p.end())),
                    y,
                    Stroke::new(h.min(SPACE_XS), TRACKS[usize::from(t.color)].1),
                );
            }
        }
        if let Some(visible) = interval(all, r, axis.first, axis.first + axis.span) {
            paint.rect_stroke(
                visible,
                RADIUS_SMALL,
                Stroke::new(STROKE_WIDTH, TEXT),
                StrokeKind::Inside,
            );
        }
        if (response.clicked() || response.dragged())
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.first = (all.at(pos.x) - axis.span / 2.0).clamp(0.0, (end - axis.span).max(0.0));
            ui.ctx().request_repaint();
        }
    }

    fn ruler(&mut self, ui: &mut Ui, axis: Axis, r: Rect, project: &Project, handle: &Handle) {
        let response = ui.interact(
            r,
            ui.scope_id().with("timeline.ruler"),
            Sense::click_and_drag(),
        );
        named(&response, "timeline.ruler", "Bars · drag to loop");
        let bar = project.tempo.bar_ticks();
        let grid = self.grid.ticks(bar, project.tempo.num);
        let current = || {
            ui.ctx()
                .pointer_latest_pos()
                .map(|p| geometry::snap(axis.at(p.x), grid))
        };
        if response.drag_started() {
            self.loop_anchor = ui
                .input(|i| i.pointer.press_origin())
                .map(|p| geometry::snap(axis.at(p.x), grid));
        }
        let proposed = self.loop_anchor.zip(current()).map(|(a, b)| LoopRegion {
            start: a.min(b),
            end: a.max(b),
        });
        let painter = ui.painter_at(r);
        if let Some(region) = proposed.or(project.loop_region)
            && let Some(rect) = interval(axis, r, f64::from(region.start), f64::from(region.end))
        {
            painter.rect_filled(rect, RADIUS_SMALL, CONTROL);
            painter.hline(
                rect.x_range(),
                rect.bottom() - HAIRLINE,
                Stroke::new(STROKE_WIDTH, TEXT),
            );
        }
        let mut last_label = f32::NEG_INFINITY;
        for (b, x) in grid_lines(axis, bar) {
            if x >= r.left() && x - last_label >= ROW_HEIGHT {
                number(
                    &painter,
                    Rect::from_min_max(pos2(x, r.top()), r.max),
                    &(u64::from(b) + 1).to_string(),
                    TEXT,
                );
                last_label = x;
            }
        }
        if response.drag_stopped() {
            self.loop_anchor = None;
            if let Some(region) = proposed.filter(|r| r.start < r.end) {
                self.loop_region = region;
                handle.user(
                    "Set loop",
                    Command::SetLoopRegion {
                        region: Some(region),
                    },
                );
            }
        } else if response.clicked()
            && let Some(t) = current()
        {
            self.cursor = t / bar * bar;
        }
    }

    /// Only the original gesture may move this placement. Its release frame still
    /// needs the drag origin to commit the edit.
    fn retain_drag(&mut self, project: &Project, ctx: &egui::Context) {
        self.drag = self.drag.filter(|d| {
            ctx.interaction_snapshot(|i| {
                i.dragged == Some(d.widget) || i.drag_stopped == Some(d.widget)
            }) && project
                .track(d.track)
                .is_some_and(|track| track.timeline.contains(&d.original))
        });
    }

    fn select(&mut self, track: TrackId, p: Placement, selection: &mut Selection) {
        *selection = Selection::Clip(track, p.clip);
        self.selected = Some((track, p));
        self.cursor = p.start;
        self.len = p.len;
    }

    fn command(&mut self, handle: &Handle, label: &str, cmds: Vec<Command>) {
        self.message.clear();
        self.changes.push(handle.submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: label.into(),
            cmds,
        }));
    }

    fn edit(&mut self, handle: &Handle, track: TrackId, old: Placement, new: Placement) {
        self.command(
            handle,
            "Edit placement",
            vec![
                Command::remove_observed_placement(track, old),
                Command::PlaceClip {
                    clip: old.clip,
                    start: new.start,
                    len: new.len,
                },
            ],
        );
        self.selected = Some((track, new));
        self.cursor = new.start;
        self.len = new.len;
    }
}
