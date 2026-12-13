//! The arrangement shares the conductor's clip ids with Scenes and the detail editor.
mod arrange;
mod audio;
mod automation;
pub(super) use automation::mode_name;
mod controls;
mod geometry;
mod header;
mod lanes;
mod locators;
mod recording;
mod takes;
#[cfg(test)]
mod tests;

use super::time_axis::{self, Axis, Scale};
use super::{
    Selection, Workspace, kit,
    selection::{Cursor, EditSelection, Items, band::Band},
    state::{DragPayload, WindowState},
    tokens::*,
    track_drop,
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
use geometry::{Edit, Snap};
use lanes::LaneFrame;
use std::sync::Arc;

pub(super) struct Timeline {
    first: f64,
    grid: Grid,
    cursor: u32,
    punch_in: bool,
    punch_out: bool,
    len: u32,
    band: Option<lanes::LaneBand>,
    drag: Option<Drag>,
    ruler_drag: Option<locators::Drag>,
    locator_menu: Option<locators::Menu>,
    marker_press: Option<crate::model::Marker>,
    locator_at: Option<(u64, u32)>,
    loop_draft: Option<controls::LoopDraft>,
    section_bars: u16,
    map: controls::MapEditor,
    message: String,
    changes: Vec<crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>>,
    committed: Vec<Done>,
    placement_edits: Vec<PlacementEdit>,
    arrangement: Option<arrange::Pending>,
    added_track: Option<TrackAddition>,
    locate: Option<Arc<Clip>>,
    plugins: track_drop::PluginDrag,
    automation: automation::Lanes,
}

/// Only the latest Add Track may move focus when its row becomes visible.
struct TrackAddition {
    panels: (bool, bool),
    selection: EditSelection,
    reply: crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>,
    committed: Option<Done>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            first: 0.0,
            grid: Grid::Bar,
            cursor: 0,
            punch_in: false,
            punch_out: false,
            len: crate::model::PPQ * 4,
            band: None,
            drag: None,
            ruler_drag: None,
            locator_menu: None,
            marker_press: None,
            locator_at: None,
            loop_draft: None,
            section_bars: 1,
            map: controls::MapEditor::default(),
            message: String::new(),
            changes: Vec::new(),
            committed: Vec::new(),
            placement_edits: Vec::new(),
            arrangement: None,
            added_track: None,
            locate: None,
            plugins: Default::default(),
            automation: Default::default(),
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

struct PlacementEdit {
    track: TrackId,
    clip: Arc<Clip>,
    old: Placement,
    new: Placement,
    fields: (u32, u32),
    reply: crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>,
    committed: Option<u64>,
}

impl PlacementEdit {
    fn visible_in(&self, project: &Project) -> bool {
        project.clip(self.new.clip).is_some_and(|(owner, clip)| {
            owner.id == self.track
                && clip.same_instance(&self.clip)
                && owner.timeline.contains(&self.new)
        })
    }
}

pub(super) fn show(
    ui: &mut Ui,
    state: &mut WindowState,
    workspace: &mut Workspace,
    view: &std::sync::Arc<View>,
    tick: f64,
) {
    let Workspace {
        browser,
        engine,
        handle,
        groups,
        selection,
        timeline,
        ..
    } = workspace;
    state.detail |= timeline.plugins.poll(handle, view.epoch(), selection);
    let playhead = view.timeline_position(tick as u64);
    let project = view.project_at(tick);
    let order = groups.rows(project);
    timeline.retain_drag(project, ui.ctx());

    egui::ScrollArea::vertical()
        .id_salt("timeline.content")
        .show(ui, |ui| {
            if let Some(error) = &timeline.plugins.error {
                probe::identify(
                    &ui.colored_label(METER_CLIP, error),
                    "timeline.track.drop.error",
                );
            }
            if !timeline.message.is_empty() {
                ui.colored_label(METER_HOT, &timeline.message);
            }
            let labels = TIMELINE_LABEL_WIDTH.min(ui.available_width() / 3.0);
            let available = ui.available_rect_before_wrap();
            let lanes = Rect::from_min_max(
                pos2(available.left() + labels, available.top()),
                available.max,
            );
            let scale = Scale::Timeline(project.meter());
            let mut axis = scale.axis(timeline.first, state.timeline_zoom, lanes);
            if let Some(pos) = ui
                .ctx()
                .pointer_hover_pos()
                .filter(|pos| lanes.intersect(ui.clip_rect()).contains(*pos))
                && !ui.input(|i| i.pointer.any_down())
            {
                let (zoom, pan) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta.x));
                axis = scale.navigate(axis, pos.x, &mut state.timeline_zoom, zoom, pan);
            }
            timeline.first = axis.first;
            let source = header::Source {
                project,
                handle,
                epoch: view.epoch(),
                recording: timeline.record_options(view),
            };
            axis = timeline.header(
                ui,
                axis,
                source,
                playhead,
                &mut state.timeline_zoom,
                selection,
            );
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
                let bars = view.bars(tick);
                let remaining = super::preview::countdown_between(bars, tick as u64, landing);
                let label = format!("{who} · bar {} · in {remaining}", bars.bar_of(landing) + 1);
                if agent_preview {
                    kit::agent_badge(ui, "timeline.upcoming", &label);
                } else {
                    probe::identify(&ui.label(label), "timeline.upcoming");
                }
            }
            let frame = LaneFrame {
                project,
                view,
                upcoming,
                handle,
                meter: project.meter(),
                grid: timeline.grid.snap(project.meter()),
                agent_preview,
                origin: ui.max_rect().min,
            };
            let mut rows = Vec::with_capacity(project.tracks.len());
            let mut headers = Vec::with_capacity(project.tracks.len());
            let mut sources = Vec::with_capacity(project.tracks.len());
            for track in order.tracks.iter() {
                let (head, lane) = row(ui, labels, "", TIMELINE_TRACK_HEIGHT);
                if !track.is_group() {
                    rows.push((track.as_ref(), lane));
                }
                let name = ui.interact(
                    head.with_max_y(head.bottom() - BUTTON_HEIGHT - SPACE_XS)
                        .with_max_x(head.right() - BUTTON_HEIGHT - SPACE_SM),
                    ui.scope_id().with(("timeline.track", track.id)),
                    Sense::click(),
                );
                probe::identify(&name, &format!("track.{}.select", track.id.0));
                super::context::show(
                    &name,
                    project,
                    |_| Some(super::context::Target::Track(track.id)),
                    |_, _| {},
                );
                if kit::clicked_on(
                    &name,
                    (view.epoch(), crate::library::Destination::new(track)),
                ) {
                    state.detail = true;
                    selection.header(ui, track);
                }
                if track.is_group() {
                    lanes::summary(ui, Axis { rect: lane, ..axis }, track, order.members(track));
                } else {
                    state.detail |=
                        timeline.lane(ui, Axis { rect: lane, ..axis }, track, &frame, selection);
                }
                if let Some(clip) = timeline.locate.take() {
                    browser.locate_audio(state, engine, &clip);
                }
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
                let source = if frame.recording_lanes(
                    ui,
                    Axis { rect: lane, ..axis },
                    labels,
                    track,
                    tick,
                ) {
                    None
                } else {
                    timeline.take_lanes(ui, &frame, axis, labels, track, selection)
                };
                browser.audio_drop(ui, lane, engine, view, |x| {
                    crate::projects::media::Destination::Timeline {
                        track: Some(track.clone()),
                        start: axis.containing_bar(x, frame.meter),
                    }
                });
                timeline.automation_rows(ui, &frame, axis, labels, track, playhead);
                headers.push(name);
                sources.push(source);
                if let Some(u) = upcoming
                    && let Some(future) = u.project.track(track.id)
                {
                    lanes::preview(
                        ui,
                        axis,
                        labels,
                        future,
                        Some(track),
                        frame.preview_color(future),
                        &u.project,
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
            // A later track or lane can change focus. Paint and announce every
            // header from the selection that won this frame.
            for ((track, name), source) in order.tracks.iter().zip(&headers).zip(sources) {
                let selected = selection.highlights(track.id);
                lanes::track_header(
                    timeline,
                    ui,
                    track,
                    selected,
                    name,
                    &frame,
                    source.as_ref(),
                    groups,
                    &order,
                );
            }
            if let Some(upcoming) = upcoming {
                for track in upcoming
                    .project
                    .tracks
                    .iter()
                    .filter(|t| project.track(t.id).is_none())
                {
                    lanes::preview(
                        ui,
                        axis,
                        labels,
                        track,
                        None,
                        frame.preview_color(track),
                        &upcoming.project,
                    );
                }
            }
            let append = timeline.append_lane(ui, labels, &frame, state, selection);
            browser.audio_drop(ui, append, engine, view, |x| {
                crate::projects::media::Destination::Timeline {
                    track: None,
                    start: axis.containing_bar(x, frame.meter),
                }
            });
            let frame = track_drop::Frame {
                project,
                visible: &order.tracks,
                epoch: view.epoch(),
                handle,
                registry: &engine.registry,
                selection,
            };
            timeline.plugins.show(
                ui,
                frame,
                track_drop::Area::Timeline {
                    headers: &headers,
                    append,
                },
            );
        });
}

impl Timeline {
    fn append_lane(
        &mut self,
        ui: &mut Ui,
        labels: f32,
        frame: &LaneFrame<'_>,
        state: &WindowState,
        selection: &EditSelection,
    ) -> Rect {
        let (head, lane) = row(ui, labels, "", CLIP_HEIGHT);
        let plus = ui
            .scope_builder(egui::UiBuilder::new().max_rect(head), |ui| {
                ui.horizontal_centered(|ui| {
                    kit::icon_action(ui, "track.add", "Add track", kit::icon::Icon::Add)
                })
                .inner
            })
            .inner;
        let hint = "Drop audio or an instrument here, or double-click to add a track";
        let target = ui.interact(
            lane,
            ui.make_persistent_id("timeline.append"),
            Sense::click(),
        );
        target.widget_info(|| WidgetInfo::labeled(Role::Button, true, hint));
        probe::identify(&target, "timeline.append");
        let caption = if lane.width() < BROWSER_WIDTH {
            "Double-click to add"
        } else {
            hint
        };
        ui.painter_at(lane).text(
            lane.center(),
            Align2::CENTER_CENTER,
            caption,
            FontId::proportional(CAPTION),
            TEXT_MUTED,
        );
        let epoch = frame.view.epoch();
        let create = super::selection::create::double_click(&target, epoch, frame.project, None);
        let activated = target.clicked() && !target.clicked_by(egui::PointerButton::Primary);
        if kit::clicked_on(&plus, (epoch, frame.project.tracks.len()))
            || create.is_some()
            || activated
        {
            self.add_track(frame, state, selection);
        }
        lane
    }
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
            .max(f64::from(
                project.markers.iter().map(|m| m.tick).max().unwrap_or(0),
            ))
            .max(project.loop_region.map_or(0.0, |r| f64::from(r.end)))
            .max(
                project
                    .tempo_changes
                    .last()
                    .map_or(0.0, |c| f64::from(c.tick)),
            )
            .max(project.meter_changes.last().map_or(0.0, |change| {
                meter.tick_of_bar(u64::from(change.bar - 1)) as f64
            }))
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

    fn set_insertion(&mut self, tick: u32, project: &Project, selection: &mut EditSelection) {
        self.cursor = tick;
        selection.choose_insertion(project, tick);
    }

    fn ruler(
        &mut self,
        ui: &Ui,
        axis: Axis,
        project: &Project,
        zoom: &mut f32,
        selection: &mut EditSelection,
    ) -> (Axis, Response) {
        let meter = project.meter();
        let (axis, response) = time_axis::ruler(
            ui,
            "timeline.ruler",
            axis,
            Scale::Timeline(project.meter()),
            zoom,
            time_axis::Wheel::Arrangement,
        );
        self.first = axis.first;
        if response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.set_insertion(axis.containing_bar(pos.x, meter), project, selection);
        }
        (axis, response)
    }

    // A prepared edit can already be in the conductor's session while the window
    // still shows the preceding bar. Keep its menu and selection on the same frame.
    pub(super) fn refresh_selection(
        &mut self,
        view: &View,
        tick: f64,
        selection: &mut EditSelection,
        window: &mut WindowState,
    ) {
        self.follow_added_track(view, selection, window);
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
        self.committed
            .retain(|done| view.session.project.rev < done.rev);
        self.finish_placement_edits(view, tick, selection);
        self.finish_arrangement(view.project_at(tick), selection);
        let old_cursor = selection.cursor;
        selection.retain_live_items(
            view.project_at(tick),
            self.changes.is_empty()
                && self.committed.is_empty()
                && self.placement_edits.is_empty()
                && self.arrangement.is_none(),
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

    pub(super) fn follow_empty_lane_cursor(&mut self, selection: &EditSelection) {
        if let (Items::None, Some(Cursor::Timeline(_, tick))) = (&selection.items, selection.cursor)
            && let Ok(tick) = u32::try_from(tick)
        {
            self.cursor = tick;
        }
    }

    pub(super) fn follow_placement(&mut self, selection: &EditSelection) {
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

    fn finish_placement_edits(&mut self, view: &View, tick: f64, selection: &mut EditSelection) {
        use crossbeam_channel::TryRecvError;

        self.placement_edits.retain_mut(|edit| {
            let still_selected = selection.focus == Selection::Clip(edit.track, edit.old.clip)
                && matches!(&selection.items, Items::Placements(ps) if ps.as_slice() == [(edit.track, edit.old)]);
            let follows_source = selection.cursor == Some(Cursor::Timeline(edit.track, u64::from(edit.old.start)));
            let same_fields = (self.cursor, self.len) == edit.fields;
            let rev = match edit.committed {
                Some(rev) => rev,
                None => match edit.reply.try_recv() {
                    Ok(Ok(done)) => {
                        edit.committed = Some(done.rev);
                        done.rev
                    }
                    Ok(Err(err)) => {
                        self.message = err.to_string();
                        if still_selected && follows_source && same_fields {
                            (self.cursor, self.len) = (edit.old.start, edit.old.len);
                        }
                        return false;
                    }
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => return false,
                },
            };
            if !still_selected {
                return false;
            }
            // The frame can predate the reply, or still show the preceding bar.
            if view.session.project.rev < rev {
                return true;
            }
            if edit.visible_in(view.project_at(tick)) {
                // An explicit paste position is independent of the selected placement.
                let cursor = selection.cursor;
                selection.placement(edit.track, edit.new, false);
                if !follows_source {
                    selection.cursor = cursor;
                } else if same_fields {
                    (self.cursor, self.len) = (edit.new.start, edit.new.len);
                }
                return false;
            }
            edit.visible_in(&view.session.project)
        });
    }

    fn edit(
        &mut self,
        handle: &Handle,
        epoch: u64,
        track: TrackId,
        clip: &Arc<Clip>,
        old: Placement,
        new: Placement,
    ) {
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
        let reply = handle.submit_checked(
            epoch,
            tx,
            "The clip changed before the placement edit.",
            move |project| {
                project
                    .clip(old.clip)
                    .is_some_and(|(owner, live)| owner.id == track && Arc::ptr_eq(live, &observed))
            },
        );
        self.placement_edits.push(PlacementEdit {
            track,
            clip: Arc::clone(clip),
            old,
            new,
            fields: (self.cursor, self.len),
            reply,
            committed: None,
        });
    }
}
