//! The arrangement shares the conductor's clip ids with Scenes and the detail editor.
mod controls;
mod geometry;
mod header;
mod lanes;
#[cfg(test)]
mod tests;

use super::{
    Selection, Workspace, kit,
    selection::{Cursor, EditSelection, Items, band::Band},
    state::{DragPayload, WindowState, ZOOM},
    tokens::*,
};
use crate::model::Meter;
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Done, Handle, Upcoming, View},
    model::{Clip, LoopRegion, Placement, Project, Track, TrackId},
    ui::probe,
};
use egui::{
    Align2, FontId, Painter, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2,
    vec2,
};
use geometry::{Axis, Edit, Snap};
use lanes::LaneFrame;
use std::sync::Arc;

pub(super) struct Timeline {
    first: f64,
    grid: Grid,
    cursor: u32,
    len: u32,
    band: Option<Band>,
    drag: Option<Drag>,
    loop_anchor: Option<u32>,
    loop_region: LoopRegion,
    section_bars: u16,
    tempo_bar: u32,
    bpm: f64,
    message: String,
    changes: Vec<crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>>,
    committed: Vec<Done>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            first: 0.0,
            grid: Grid::Bar,
            cursor: 0,
            len: crate::model::PPQ * 4,
            band: None,
            drag: None,
            loop_anchor: None,
            loop_region: LoopRegion {
                start: 0,
                end: crate::model::PPQ * 4,
            },
            section_bars: 1,
            tempo_bar: 2,
            bpm: 120.0,
            message: String::new(),
            changes: Vec::new(),
            committed: Vec::new(),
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
    fn snap(self, meter: Meter<'_>) -> Snap<'_> {
        match self {
            Self::Bar => Snap::Bars(meter),
            Self::Beat => Snap::Beats(meter),
            Self::Sixteenth => Snap::Ticks(crate::model::PPQ / 4),
            Self::Off => Snap::Ticks(1),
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

#[derive(Clone)]
struct Drag {
    clip: Arc<Clip>,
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
        engine,
        handle,
        selection,
        timeline,
        ..
    } = workspace;
    let tick = handle.clock().1.max(0.0);
    let playhead = view.timeline_position(tick as u64);
    let project = view.project_at(tick);
    timeline.retain_drag(project, ui.ctx());

    egui::ScrollArea::vertical()
        .id_salt("timeline.content")
        .show(ui, |ui| {
            timeline.toolbar(ui, state, handle, project, view, selection);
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
            timeline.header(ui, axis, project, handle, playhead, selection);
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
                let bars = project.bars(&view.session.perf);
                let (num, den) = bars.signature_at(tick as u64);
                let remaining = super::preview::countdown(
                    landing - tick as u64,
                    crate::model::bar_ticks(num, den),
                    num,
                );
                let label = format!("{who} · bar {} · in {remaining}", bars.bar_of(landing) + 1);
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
                meter: project.meter(),
                grid: timeline.grid.snap(project.meter()),
                agent_preview,
                origin: ui.max_rect().min,
            };
            let mut rows = Vec::new();
            for track in &project.tracks {
                let (head, lane) = row(ui, labels, "", CLIP_HEIGHT);
                rows.push((track.as_ref(), lane));
                let name = ui.interact(
                    head,
                    ui.scope_id().with(("timeline.track", track.id)),
                    Sense::click(),
                );
                named(&name, &format!("track.{}.select", track.id.0), &track.name);
                super::receive_track_plugin(&name, project, track.id, engine, handle);
                if name.clicked() {
                    state.detail = true;
                    selection.track(track.id);
                }
                let selected = matches!(selection.focus, Selection::Track(id) | Selection::Clip(id, _) if id == track.id);
                lanes::track_header(ui, head, track, selected, &name);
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
            timeline.finish_band(ui, axis, &rows, &frame, selection);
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

/// The song's bar lines in view: each bar (from 0) and where it starts.
fn bar_lines(axis: Axis, meter: Meter<'_>) -> impl Iterator<Item = (u64, f32)> {
    let first = meter.bar_of(axis.first.max(0.0) as u64);
    let last = meter.bar_of((axis.first + axis.span).max(0.0) as u64) + 1;
    (first..=last).map(move |b| (b, axis.x(meter.tick_of_bar(b) as f64)))
}

/// The beat lines in view: within each bar, the beats of its signature.
fn beat_lines(axis: Axis, meter: Meter<'_>) -> impl Iterator<Item = f32> {
    let bars = bar_lines(axis, meter).map(|(bar, _)| bar);
    bars.flat_map(move |bar| geometry::beats(meter, bar).skip(1))
        .map(move |tick| axis.x(tick as f64))
}

impl Timeline {
    fn overview(&mut self, ui: &mut Ui, axis: Axis, project: &Project, r: Rect) {
        let response = ui.interact(
            r,
            ui.scope_id().with("timeline.overview"),
            Sense::click_and_drag(),
        );
        named(&response, "timeline.overview", "Arrangement overview");
        let meter = project.meter();
        let end = f64::from(project.timeline_end())
            .max(meter.tick_of_bar(project.song.bars()) as f64)
            .max(project.loop_region.map_or(0.0, |r| f64::from(r.end)))
            .max(
                project
                    .tempo_changes
                    .last()
                    .map_or(0.0, |c| f64::from(c.tick)),
            )
            .max(axis.first + axis.span)
            .max(meter.tick_of_bar(16) as f64);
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
            paint.rect_filled(visible, RADIUS_SMALL, PANEL_HIGHLIGHT);
            paint.rect_stroke(
                visible,
                RADIUS_SMALL,
                Stroke::new(HAIRLINE, TEXT_MUTED),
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

    fn ruler(
        &mut self,
        ui: &mut Ui,
        axis: Axis,
        r: Rect,
        project: &Project,
        handle: &Handle,
        selection: &mut EditSelection,
    ) {
        let response = ui.interact(
            r,
            ui.scope_id().with("timeline.ruler"),
            Sense::click_and_drag(),
        );
        named(&response, "timeline.ruler", "Bars · drag to loop");
        let bar = project.tempo.bar_ticks();
        let meter = project.meter();
        let grid = self.grid.snap(meter);
        let pointer = response.interact_pointer_pos().map(|pos| pos.x);
        if response.drag_started() {
            self.loop_anchor = ui
                .input(|i| i.pointer.press_origin())
                .map(|p| geometry::snap(axis.at(p.x), grid));
        }
        let proposed = self.loop_anchor.zip(pointer).map(|(a, x)| {
            let b = geometry::snap(axis.at(x), grid);
            LoopRegion {
                start: a.min(b),
                end: a.max(b),
            }
        });
        let painter = ui.painter_at(r);
        if let Some(region) = proposed.or(project.loop_region)
            && let Some(rect) = interval(axis, r, f64::from(region.start), f64::from(region.end))
        {
            let end = rect.right();
            let strip = Rect::from_min_max(rect.min, pos2(end, rect.top() + SPACE_XS));
            painter.rect_filled(strip, RADIUS_MARKER, TEXT_MUTED);
        }
        let beat = bar / u32::from(project.tempo.num);
        let beat_width = axis.x(f64::from(beat)) - axis.x(0.0);
        if beat_width >= SPACE_SM {
            for x in beat_lines(axis, meter) {
                painter.vline(
                    x,
                    (r.bottom() - SPACE_XS)..=r.bottom(),
                    Stroke::new(HAIRLINE, LINE_STRONG),
                );
            }
        }
        let mut last_label = f32::NEG_INFINITY;
        for (b, x) in bar_lines(axis, meter) {
            painter.vline(
                x,
                (r.bottom() - SPACE_SM)..=r.bottom(),
                Stroke::new(HAIRLINE, TEXT_MUTED),
            );
            if x >= r.left() && x - last_label >= ROW_HEIGHT {
                number(
                    &painter,
                    Rect::from_min_max(pos2(x, r.top()), r.max),
                    &(b + 1).to_string(),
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
            && let Some(x) = pointer
        {
            self.cursor = axis.containing_bar(x, meter);
            selection.choose_insertion(project, self.cursor);
        }
    }

    // A prepared edit can already be in the conductor's session while the window
    // still shows the preceding bar. Keep its menu and selection on the same frame.
    pub(super) fn refresh_selection(
        &mut self,
        view: &View,
        tick: f64,
        selection: &mut EditSelection,
        detail: &mut bool,
    ) {
        self.changes.retain(|reply| match reply.try_recv() {
            Ok(Ok(done)) => {
                self.committed.push(done);
                false
            }
            Ok(Err(err)) => {
                self.message = err.to_string();
                false
            }
            Err(crossbeam_channel::TryRecvError::Empty) => true,
            _ => false,
        });
        // A reply may arrive after the shell captured this frame. Keep the edit
        // pending for selection purposes until a frame includes its revision.
        self.committed.retain(|done| {
            if view.session.project.rev < done.rev {
                return true;
            }
            if let Some(crate::command::Created::Track(track)) = done.created.first() {
                selection.reconcile(|s| s.track(*track));
                *detail = true;
            }
            false
        });
        let old_cursor = selection.cursor;
        selection.retain_live_items(
            view.project_at(tick),
            self.changes.is_empty() && self.committed.is_empty(),
        );
        if old_cursor != selection.cursor {
            self.follow_placement(selection);
        }
    }

    /// Only the original gesture may move this placement. Its release frame still
    /// needs the drag origin to commit the edit.
    fn retain_drag(&mut self, project: &Project, ctx: &egui::Context) {
        if let Some(d) = &self.drag {
            let held = ctx.input(|i| i.pointer.primary_down())
                || ctx.interaction_snapshot(|i| {
                    i.dragged == Some(d.widget) || i.drag_stopped == Some(d.widget)
                });
            let original = project.clip(d.original.clip).is_some_and(|(track, clip)| {
                track.id == d.track
                    && track.timeline.contains(&d.original)
                    && Arc::ptr_eq(clip, &d.clip)
            });
            if !held || !original {
                self.drag = None;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn placement_fields(&self) -> (u32, u32) {
        (self.cursor, self.len)
    }

    fn follow_placement(&mut self, selection: &EditSelection) {
        if let Some(Cursor::Timeline(track, tick)) = selection.cursor
            && let Items::Placements(placements) = &selection.items
            && let Some((_, p)) = placements
                .iter()
                .find(|(t, p)| *t == track && u64::from(p.start) == tick)
        {
            self.cursor = p.start;
            self.len = p.len;
        }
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

    fn edit(
        &mut self,
        handle: &Handle,
        epoch: u64,
        track: TrackId,
        clip: &Arc<Clip>,
        old: Placement,
        new: Placement,
    ) -> Placement {
        // A move or the right edge keeps the offset; the left edge moves it
        // with the start, so the notes stay where they sound.
        let offset = if new.end() == old.end() && new.start != old.start {
            (i64::from(old.offset) + i64::from(new.start) - i64::from(old.start))
                .clamp(0, i64::from(u32::MAX)) as u32
        } else {
            old.offset
        };
        let new = Placement { offset, ..new };
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: "Edit placement".into(),
            cmds: vec![
                Command::remove_observed_placement(track, old),
                Command::PlaceClip {
                    clip: old.clip,
                    start: new.start,
                    len: new.len,
                    offset: Some(offset),
                },
            ],
        };
        let observed = Arc::clone(clip);
        self.message.clear();
        self.changes.push(handle.submit_checked(
            epoch,
            tx,
            "The clip changed before the placement edit.",
            move |project| {
                project
                    .clip(old.clip)
                    .is_some_and(|(owner, live)| owner.id == track && Arc::ptr_eq(live, &observed))
            },
        ));
        self.cursor = new.start;
        self.len = new.len;
        new
    }
}
