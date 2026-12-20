//! Clip launcher. The grid scrolls in two dimensions. Its row labels, track
//! headers follow just the axis they share with the cells.
mod cells;
mod create_menu;
#[cfg(test)]
mod selection_tests;
mod song;
mod strips;
use super::track_drop;
pub(super) use strips::{TrackControls, mixer};
mod track_menu;

use super::{
    Selection, Workspace, kit,
    selection::{Cell, EditSelection, band::Band, create},
    state::{DragPayload, WindowState},
    tokens as t,
};
use crate::{
    agent::jam::Sections,
    command::{At, Author, Command, Refusal, Transaction},
    conductor::{Done, Handle, View},
    model::{Clip, ClipId, Project, Scene, SceneId, Track, TrackId},
    ui::probe,
};
use egui::{Align, Color32, Id, Layout, Rect, Response, ScrollArea, Ui, UiBuilder, pos2, vec2};
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{Arc, Weak},
};

#[derive(Clone)]
struct Creation {
    cell: Cell,
    reply: crossbeam_channel::Receiver<Result<Done, Refusal>>,
}

#[derive(Clone, Default)]
struct State {
    epoch: u64,
    pending: Option<(EditSelection, Creation)>,
    plugins: track_drop::PluginDrag,
    error: Option<String>,
    rename: Option<(SceneId, String)>,
    cache: cells::Cache,
    band: Option<Band>,
}

struct Frame<'a> {
    view: &'a View,
    project: &'a Project,
    tick: u64,
    playing: bool,
    slot: Option<(usize, u64)>,
    sections: Option<Sections>,
    queued_at: Option<Landing>,
    section_at: Option<Landing>,
    handle: &'a Handle,
    at: At,
    created: std::cell::RefCell<Option<Creation>>,
}

/// The same time is shown in the header, row and cells for a proposal.
struct Landing {
    bar: u64,
    remaining: String,
}

impl Landing {
    fn new(at: u64, now: u64, bars: crate::model::Meter<'_>) -> Self {
        Self {
            bar: bars.bar_of(at) + 1,
            remaining: if at > now {
                format!("in {}", super::preview::countdown_between(bars, now, at))
            } else {
                "now".into()
            },
        }
    }
}

impl std::fmt::Display for Landing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bar {} · {}", self.bar, self.remaining)
    }
}

impl Creation {
    fn submit(
        handle: &Handle,
        view: &View,
        project: &Project,
        track: TrackId,
        dest: create::Destination,
        open: Option<&super::context::Open>,
    ) -> Self {
        let cell = Cell {
            track,
            scene: dest.scene(project),
            clip: ClipId(project.next_id),
        };
        let reply = match open {
            Some(target) => target.submit(handle, dest.transaction(project, track)),
            None => create::submit(handle, view.epoch(), project, track, dest),
        };
        Creation { cell, reply }
    }
}

impl Frame<'_> {
    fn create_clip(
        &self,
        track: &Track,
        dest: create::Destination,
        open: Option<&super::context::Open>,
    ) {
        self.created.replace(Some(Creation::submit(
            self.handle,
            self.view,
            self.project,
            track.id,
            dest,
            open,
        )));
    }
    fn launch(&self, label: &str, cmd: Command) {
        self.launch_at(label, cmd, None);
    }
    fn menu_edit(&self, open: Option<&super::context::Open>, label: &str, cmd: Command) {
        match open {
            Some(target) => drop(target.submit(
                self.handle,
                Transaction {
                    cmds: vec![cmd],
                    at: At::Now,
                    author: Author::User,
                    label: label.into(),
                },
            )),
            None => self.handle.user(label, cmd),
        }
    }
    fn launch_transaction(&self, label: &str, cmd: Command) -> Transaction {
        let mut cmds = vec![cmd];
        if !self.playing && matches!(cmds[0], Command::LaunchClip { .. }) {
            cmds.push(Command::Play);
        }
        Transaction {
            author: Author::User,
            label: label.into(),
            at: self.at,
            cmds,
        }
    }
    fn launch_at(&self, label: &str, cmd: Command, open: Option<&super::context::Open>) {
        let tx = self.launch_transaction(label, cmd);
        match open {
            Some(target) => drop(target.submit(self.handle, tx)),
            None => self.handle.send(tx),
        }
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

fn with_previews<'a, T: Clone>(
    current: &'a [T],
    future: Option<&[T]>,
) -> std::borrow::Cow<'a, [T]> {
    match future {
        Some(extra) if !extra.is_empty() => std::borrow::Cow::Owned([current, extra].concat()),
        _ => std::borrow::Cow::Borrowed(current),
    }
}

fn state_id() -> Id {
    Id::unique("scenes.view.state")
}

pub(super) fn slot_menu(epoch: u64, track: TrackId, scene: SceneId) -> Id {
    Id::unique(("scenes.slot", epoch, track, scene))
}

fn launch_id(epoch: u64) -> Id {
    Id::unique(("scenes.launch", epoch))
}

pub(super) fn launch_picker(ui: &mut Ui, epoch: u64) {
    let id = launch_id(epoch);
    let mut immediate = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or_default();
    if ui.available_size_before_wrap().x < t::LAUNCH_WIDTH {
        ui.end_row();
    }
    let size = vec2(ui.available_size_before_wrap().x, t::BUTTON_HEIGHT);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        let picker = egui::ComboBox::from_id_salt(id)
            .width(t::LAUNCH_WIDTH)
            .selected_text(if immediate { "Now" } else { "1 bar" })
            .show_ui(ui, |ui| {
                for (now, label, suffix) in [(true, "Now", "now"), (false, "1 bar", "bar")] {
                    named(
                        ui.selectable_value(&mut immediate, now, label),
                        &format!("scenes.quantize.{suffix}"),
                    );
                }
            });
        named(picker.response, "scenes.quantize")
            .on_hover_text("Launch scenes and clips immediately or at the next bar")
            .accessible_name("Launch quantisation");
        if ui.available_width() >= t::LAUNCH_WIDTH {
            ui.weak("Launch on");
        }
    });
    ui.data_mut(|d| d.insert_temp(id, immediate));
}

pub(super) fn show(
    ui: &mut Ui,
    window: &mut WindowState,
    workspace: &mut Workspace,
    frame_view: &Arc<View>,
) {
    let id = state_id();
    let mut state: State = ui.data_mut(|d| d.remove_temp(id)).unwrap_or_default();
    let (playing, tick) = super::transport::position(&workspace.handle, frame_view);
    let project = frame_view.project_at(tick);
    if state.epoch != frame_view.epoch() {
        state = State {
            epoch: frame_view.epoch(),
            ..State::default()
        };
    } else if let Some((issued, request)) = state.pending.take() {
        use crossbeam_channel::TryRecvError;
        match request.reply.try_recv() {
            Ok(Ok(done)) if workspace.selection.unchanged_since(&issued) => {
                // Publication precedes the reply, but can follow this frame's snapshot.
                let current = workspace.handle.view();
                let p = &current.session.project;
                if current.epoch() == frame_view.epoch()
                    && request.cell.is_live(p)
                    && create::survives(p, &done, request.cell.clip)
                {
                    workspace
                        .selection
                        .reconcile(|s| s.cell(request.cell, false));
                    window.detail = true;
                }
            }
            Ok(Err(err)) => state.error = Some(err.to_string()),
            Err(TryRecvError::Empty) => state.pending = Some((issued, request)),
            Ok(Ok(_)) | Err(TryRecvError::Disconnected) => {}
        }
    }
    window.detail |= state.plugins.poll(
        &workspace.handle,
        frame_view.epoch(),
        &mut workspace.selection,
    );
    state.cache.refresh(frame_view, project);
    let sections = workspace.agent.status(|s| s.sections.clone());
    let tick = tick as u64;
    let pending = frame_view
        .upcoming
        .as_ref()
        .filter(|u| u.landing_bar > tick);
    let bars = frame_view.bars(tick as f64);
    let queued_at = pending.map(|u| Landing::new(u.landing_bar, tick, bars));
    let section_at = sections.as_ref().filter(|s| s.next.is_some()).map(|s| {
        let at = bars.tick_of_bar(u64::from(s.switch_bar));
        Landing::new(at, tick, bars)
    });
    let handle = &workspace.handle;
    if let Some(at) = &queued_at {
        if state.cache.authors.is_empty() {
            named(ui.label(format!("Queued · {at}")), "scenes.upcoming");
        } else {
            kit::agent_badge(
                ui,
                "scenes.upcoming",
                &format!("{} · {at}", state.cache.authors),
            );
        }
    }
    if let Some(error) = state.error.as_deref() {
        ui.colored_label(t::METER_CLIP, error);
    }
    if let Some(error) = &state.plugins.error {
        named(
            ui.colored_label(t::METER_CLIP, error),
            "scenes.track.drop.error",
        );
    }
    let immediate = ui
        .data(|d| d.get_temp::<bool>(launch_id(frame_view.epoch())))
        .unwrap_or_default();
    let frame = Frame {
        view: frame_view,
        project,
        playing,
        tick,
        slot: super::clip_meter::current_slot(frame_view, project, playing, tick),
        sections,
        queued_at,
        section_at,
        handle,
        created: Default::default(),
        at: if immediate { At::Now } else { At::NextBar },
    };
    let avail = ui.available_rect_before_wrap();
    let label_width = t::SCENE_LABEL_WIDTH.min(avail.width() * 0.38);
    let split = avail.left() + label_width;
    let top = (avail.top() + t::SPACE_XXL).min(avail.bottom());
    let bottom = avail.bottom();
    let body = Rect::from_min_max(pos2(split, top), pos2(avail.right(), bottom));
    if !body.is_positive() {
        ui.data_mut(|d| d.insert_temp(id, state));
        return;
    }
    // Append genuinely new objects from the published preview without moving
    // existing controls. They become editable only after the landing tick.
    let rows = with_previews(
        &project.scenes,
        pending.map(|_| state.cache.future_rows.as_slice()),
    );
    let order = workspace.groups.rows(project);
    let columns = with_previews(
        &order.tracks,
        pending.map(|_| state.cache.future_columns.as_slice()),
    );
    let n = columns.len();
    let pitch = t::SCENE_TRACK_WIDTH + t::SPACE_XS;
    let row = t::CLIP_HEIGHT + t::SPACE_XS;
    let mut content = child(ui, "cells", body, body);
    let mut select = None;
    let scrolled = ScrollArea::both()
        .id_salt(("clips", frame_view.epoch()))
        .auto_shrink([false, false])
        .show_viewport(&mut content, |ui, viewport| {
            let origin = ui.max_rect().min;
            ui.set_min_size(vec2(pitch * n as f32, row * (rows.len() + 1) as f32));
            let background = ui.interact(
                ui.clip_rect(),
                ui.make_persistent_id("scene-grid-background"),
                egui::Sense::click_and_drag(),
            );
            if let Some(band) = Band::start(&background, origin) {
                state.band = Some(band);
            } else if background.clicked() {
                workspace.selection.clear();
            }
            let mut cells = Vec::new();
            let tracks = visible(viewport.left(), viewport.width(), pitch, n);
            let visible_rows = visible(viewport.top(), viewport.height(), row, rows.len());
            for ri in visible_rows.clone() {
                let scene = &rows[ri];
                for ti in tracks.clone() {
                    let track = &columns[ti];
                    let rect = Rect::from_min_size(
                        origin + vec2(ti as f32 * pitch, ri as f32 * row),
                        vec2(pitch - t::SPACE_XS, t::CLIP_HEIGHT),
                    );
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    if track.is_group() && ti < order.tracks.len() {
                        if ri < project.scenes.len() {
                            cells::group(ui, rect, scene, track, &frame, order.members(track));
                        }
                        continue;
                    }
                    if ri < project.scenes.len() && ti < order.tracks.len() {
                        workspace.browser.audio_drop(
                            ui,
                            rect,
                            &workspace.engine,
                            frame_view,
                            |_| crate::projects::media::Destination::Cell {
                                track: track.clone(),
                                scene: scene.clone(),
                            },
                        );
                    }
                    if let Some((response, cell)) = cells::draw(
                        ui,
                        rect,
                        scene,
                        track,
                        &frame,
                        &mut state.cache,
                        &workspace.selection,
                    ) {
                        if let Some(cell) = cell {
                            cells.push((
                                cell,
                                rect.with_max_y(response.rect.bottom())
                                    .intersect(ui.clip_rect()),
                            ));
                            if response.clicked() {
                                let extend = ui.input(|i| i.modifiers.shift);
                                workspace.selection.cell(cell, extend);
                                window.detail |= !extend;
                            }
                        } else if create::double_click(&response, frame_view.epoch(), project, None)
                            .is_some()
                        {
                            workspace.selection.scene_cursor(track.id, scene.id);
                            frame.create_clip(track, create::Destination::Slot(scene.id), None);
                            egui::Popup::close_all(ui.ctx());
                        } else if let Some(band) = Band::start(&response, origin) {
                            state.band = Some(band);
                        } else if response.clicked() {
                            workspace.selection.scene_cursor(track.id, scene.id);
                        }
                    }
                }
            }
            for ti in tracks.clone().take_while(|&i| i < order.tracks.len()) {
                if columns[ti].is_group() {
                    continue;
                }
                let rect = Rect::from_min_size(
                    origin + vec2(ti as f32 * pitch, rows.len() as f32 * row),
                    vec2(t::SCENE_TRACK_WIDTH, t::CLIP_HEIGHT),
                );
                cells::add(ui, rect, &frame, Some(&columns[ti]));
            }
            if let Some(band) = state.band {
                if let Some((rect, released)) = band.bounds(ui, origin, ui.clip_rect()) {
                    Band::paint(ui, rect);
                    if released {
                        let hits = cells
                            .into_iter()
                            .filter(|(_, area)| area.intersects(rect))
                            .map(|(cell, _)| cell)
                            .collect();
                        workspace.selection.cells(hits, band.extend);
                        state.band = None;
                    }
                } else {
                    state.band = None;
                }
            }
            (origin, visible_rows, tracks, background)
        });
    let (origin, visible_rows, tracks, background) = scrolled.inner;
    let labels = Rect::from_min_max(pos2(avail.left(), top), pos2(split, bottom));
    for ri in visible_rows {
        let scene = &rows[ri];
        let rect = Rect::from_min_size(
            pos2(avail.left(), origin.y + ri as f32 * row),
            vec2(label_width - t::SPACE_XS, t::CLIP_HEIGHT),
        );
        let mut part = child(ui, ("row", scene.id), rect, labels);
        let up_next = frame
            .sections
            .as_ref()
            .is_some_and(|s| s.next == Some(scene.id));
        let outlined = if let Some(at) = frame
            .queued_at
            .as_ref()
            .filter(|_| ri >= project.scenes.len())
        {
            cells::upcoming_scene(&mut part, rect, scene, at, !state.cache.authors.is_empty());
            true
        } else {
            cells::scene_label(&mut part, rect, scene, &frame, &mut state.rename, up_next)
        };
        if outlined {
            let full = rect.with_max_x(
                (origin.x + pitch * n as f32 - t::SPACE_XS).clamp(rect.right(), avail.right()),
            );
            let clip = Rect::from_min_max(labels.min, body.max);
            let band = child(ui, ("proposal", scene.id), full, clip);
            let agent = up_next || !state.cache.authors.is_empty();
            kit::dashed(&band, full, if agent { t::AGENT } else { t::TEXT_MUTED });
        }
    }
    let add_row = Rect::from_min_size(
        pos2(avail.left(), origin.y + rows.len() as f32 * row),
        vec2(label_width - t::SPACE_XS, t::CLIP_HEIGHT),
    );
    let plus = child(ui, "new scene", add_row, labels);
    cells::add(&plus, add_row, &frame, None);
    let corner = Rect::from_min_max(avail.min, pos2(split - t::SPACE_XS, top));
    ui.painter_at(corner).text(
        corner.left_center() + egui::Vec2::X * t::SPACE_SM,
        egui::Align2::LEFT_CENTER,
        "Scenes",
        egui::FontId::proportional(t::CAPTION),
        t::TEXT_MUTED,
    );
    let right = Rect::from_min_max(pos2(split, avail.top()), avail.max);
    for ti in tracks {
        let track = &columns[ti];
        let x = origin.x + ti as f32 * pitch;
        let heading = Rect::from_min_max(pos2(x, avail.top()), pos2(x + pitch - t::SPACE_XS, top));
        let mut header = child(ui, ("header", track.id), heading, right);
        if let Some(at) = frame
            .queued_at
            .as_ref()
            .filter(|_| ti >= order.tracks.len())
        {
            named(
                header.label(format!("{} · {at}", track.name)),
                &format!("track.{}.preview", track.id.0),
            );
            continue;
        }
        let selected = workspace.selection.highlights(track.id);
        let head = heading.with_max_y(top - t::SPACE_XS);
        let head = if track.is_group() {
            let fold = head.with_max_x(head.left() + t::BUTTON_HEIGHT);
            workspace
                .groups
                .chevron(&header, track, fold, &format!("track.{}", track.id.0));
            head.with_min_x(fold.right())
        } else {
            head
        };
        let chip = track_header(&header, head, track, selected, &frame, &mut select);
        if kit::clicked_on(
            &chip,
            (frame_view.epoch(), crate::library::Destination::new(track)),
        ) {
            workspace.selection.header(&header, track);
            window.detail = true;
        }
    }
    order.brackets(
        &child(ui, "group-brackets", right, right),
        pos2(origin.x, avail.top()),
        pitch,
    );
    state.plugins.show(
        ui,
        track_drop::Frame {
            project,
            visible: &order.tracks,
            epoch: frame_view.epoch(),
            handle: &workspace.handle,
            registry: &workspace.engine.registry,
            selection: &workspace.selection,
        },
        track_drop::Area::Scenes(track_drop::Grid {
            bounds: right,
            first: origin.x,
            header_end: top - t::SPACE_XS,
            pitch,
        }),
    );
    if let Some(selected) = select {
        match selected {
            Selection::Track(track) => workspace.selection.track(track),
            Selection::Clip(track, clip) => workspace.selection.cell(
                Cell {
                    track,
                    clip,
                    scene: None,
                },
                false,
            ),
            Selection::None => workspace.selection.clear(),
        }
        window.detail = true;
    }
    if let Some(pending) = frame.created.take() {
        state.pending = Some((workspace.selection.clone(), pending));
        state.error = None;
    }
    ui.advance_cursor_after_rect(avail);
    ui.data_mut(|d| d.insert_temp(id, state));
    named(background, "scenes.grid").context_menu(|ui| {
        workspace.create_menu(ui, super::state::View::Scenes, frame_view, "context");
    });
}

fn track_header(
    header: &Ui,
    head: Rect,
    track: &Track,
    selected: bool,
    frame: &Frame,
    select: &mut Option<Selection>,
) -> Response {
    let id = format!("track.{}.select", track.id.0);
    let chip = named(
        header.interact(
            head,
            header.make_persistent_id(&id),
            egui::Sense::click_and_drag(),
        ),
        &id,
    );
    chip.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, selected, &track.name)
    });
    let p = header.painter_at(head);
    if selected {
        p.add(t::CONTROL_SHADOW.as_shape(head, t::RADIUS_INNER));
    }
    p.rect_filled(
        head,
        t::RADIUS_INNER,
        if selected { t::CONTROL } else { t::RAISED },
    );
    if chip.has_focus() || selected {
        p.rect_stroke(
            head,
            t::RADIUS_INNER,
            egui::Stroke::new(t::HAIRLINE, if selected { color(track) } else { t::TEXT }),
            egui::StrokeKind::Inside,
        );
    }
    let swatch = Rect::from_center_size(
        pos2(head.left() + t::SPACE_LG, head.center().y),
        egui::Vec2::splat(t::SPACE_MD),
    );
    p.rect_filled(swatch, t::RADIUS_MARKER, color(track));
    let menu_rect = Rect::from_min_max(
        pos2(head.right() - t::SPACE_XL, head.top()),
        head.right_bottom(),
    );
    let mut title = Rect::from_min_max(
        pos2(swatch.right() + t::SPACE_SM, head.top()),
        menu_rect.left_bottom(),
    );
    if let Some(target) = frame.project.track(track.id).filter(|t| t.frozen.is_some()) {
        let rect = title.with_min_x(title.right() - t::SPACE_XL);
        title.max.x = rect.left();
        super::freeze::snowflake(
            header,
            rect,
            frame.view,
            target,
            &format!("track.{}", track.id.0),
        );
    }
    p.with_clip_rect(p.clip_rect().intersect(title)).text(
        title.left_center(),
        egui::Align2::LEFT_CENTER,
        &track.name,
        egui::FontId::proportional(t::BODY),
        t::TEXT,
    );
    chip.dnd_set_drag_payload(DragPayload::Track(track.id));
    super::context::show(
        &chip,
        frame.project,
        |_| Some(super::context::Target::Track(track.id)),
        |ui, open| track_menu::show(ui, frame, track, select, Some(open)),
    );
    let menu_id = format!("track.{}.menu", track.id.0);
    let menu = named(
        header.interact(
            menu_rect,
            header.make_persistent_id((
                &menu_id,
                frame.view.epoch(),
                Arc::as_ptr(&track.allocation),
            )),
            egui::Sense::click(),
        ),
        &menu_id,
    );
    menu.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} menu", track.name))
    });
    let popup = egui::Popup::menu(&menu);
    if header.rect_contains_pointer(head) || menu.has_focus() || popup.is_open() {
        let dots = egui::WidgetText::from(kit::icon::Icon::More.text()).into_galley(
            header,
            None,
            menu_rect.width(),
            egui::TextStyle::Button,
        );
        p.galley(menu_rect.center() - dots.size() * 0.5, dots, t::TEXT);
    }
    popup.show(|ui| track_menu::show(ui, frame, track, select, None));
    chip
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
    #[test]
    fn click_from_a_captured_frame_cannot_assign_a_clip_in_a_replacement_project() {
        create_clip_from_scene(true);
    }

    #[test]
    fn creating_a_clip_in_a_scene_opens_the_editor_at_that_scene() {
        create_clip_from_scene(false);
    }

    fn workspace(handle: &Handle, case: &str) -> Workspace {
        use crate::{agent, api::EngineApi};
        let data =
            std::env::temp_dir().join(format!("km-scene-frame-{}-{case}", std::process::id()));
        let engine = EngineApi::default();
        let agent = agent::spawn_with(
            handle.clone(),
            engine.registry.clone(),
            agent::scripted_models(vec![], vec![]),
            agent::outside::Outside::new(None, data).without_provider(),
        );
        Workspace {
            handle: handle.in_epoch(handle.view().epoch()),
            engine,
            agent,
            selection: Default::default(),
            groups: Default::default(),
            clipboard: Default::default(),
            gallery: Default::default(),
            studio: Default::default(),
            timeline: Default::default(),
            browser: Default::default(),
            editors: Default::default(),
            devices: Default::default(),
            band: Default::default(),
        }
    }

    fn playing_scene(case: &str, playback: Vec<Command>) -> (Workspace, WindowState, Arc<View>) {
        use crate::{
            command::{Session, apply_tx},
            conductor,
        };
        let mut cmds = vec![
            Command::AddTrack {
                name: "Keys".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: Some(1),
                notes: None,
                launch: Some(false),
            },
            Command::AddScene {
                name: "Verse".into(),
            },
            Command::AddScene {
                name: "Intro".into(),
            },
            Command::SetSceneClip {
                scene: SceneId(2),
                track: TrackId(0),
                clip: Some(ClipId(1)),
            },
            Command::SetMeterChange {
                bar: 2,
                num: Some(3),
                den: Some(8),
            },
        ];
        cmds.extend(playback);
        let session = apply_tx(
            Session::default(),
            &Transaction {
                author: Author::User,
                at: At::Now,
                label: "Play across a meter change".into(),
                cmds,
            },
            0,
        )
        .unwrap()
        .session;
        let (handle, _clock, _) = conductor::spawn(session, Box::new(|_| true));
        let mut workspace = workspace(&handle, case);
        workspace.selection.cell(
            Cell {
                track: TrackId(0),
                clip: ClipId(1),
                scene: Some(SceneId(2)),
            },
            false,
        );
        let state = WindowState {
            view: super::super::state::View::Scenes,
            ..Default::default()
        };
        (workspace, state, handle.view())
    }

    #[test]
    fn a_repeated_clip_and_its_scene_count_the_same_bars() {
        let (mut workspace, mut state, view) = playing_scene(
            "repeat",
            vec![
                Command::PlaceClip {
                    clip: ClipId(1),
                    start: 0,
                    len: 10_000,
                    offset: None,
                },
                Command::PlayTimeline,
            ],
        );
        // The second pass starts at 3840. Its first 3/8 bar ends at 5280.
        workspace.handle.shared().clock.set(true, 5280.0);
        let ctx = egui::Context::default();
        kit::font::install(&ctx);
        ctx.enable_accesskit();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            show(ui, &mut state, &mut workspace, &view)
        });
        out.textures_delta.clear();
        let tree = out.platform_output.accesskit_update.unwrap();
        let caption = |id| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some(id))
                .and_then(|(_, node)| node.value())
        };
        assert_eq!(caption("scenes.cell.2.0.select"), Some("Playing · 2/3"));
        assert_eq!(caption("scene.2.menu"), Some("Playing · 2 / 3"));
    }

    #[test]
    fn retaining_a_shared_clip_keeps_the_surviving_scenes_meter_and_paste_cursor() {
        let intro = Cell {
            track: TrackId(0),
            clip: ClipId(1),
            scene: Some(SceneId(3)),
        };
        let assign = |clip| Command::SetSceneClip {
            scene: SceneId(3),
            track: intro.track,
            clip,
        };
        let (mut workspace, state, view) = playing_scene(
            "shared",
            vec![
                assign(Some(intro.clip)),
                Command::SetSong {
                    slots: [3, 2]
                        .map(|id| crate::model::SongSlot {
                            scene: SceneId(id),
                            bars: 1,
                        })
                        .into(),
                    looped: false,
                },
            ],
        );
        workspace.selection.cell(intro, true);
        workspace
            .selection
            .choose_insertion(&view.session.project, 9120);
        let cursor = workspace.selection.cursor;
        let first_bar = |work: &Workspace, view: &View| {
            let project = &view.session.project;
            let (track, clip) = project.clip(intro.clip).unwrap();
            work.clip_meter(&state, view, project, track, clip, (false, 0))
                .0
                .tick_of_bar(1)
        };
        assert_eq!(first_bar(&workspace, &view), 3840);
        workspace
            .handle
            .submit(Transaction {
                cmds: vec![assign(None)],
                author: Author::Api,
                label: "Unassign Intro".into(),
                at: At::Now,
            })
            .recv()
            .unwrap()
            .unwrap();
        let view = workspace.handle.view();
        workspace.selection.retain_live_cells(&view.session.project);
        assert_eq!(workspace.selection.cursor, cursor);
        assert_eq!(first_bar(&workspace, &view), 1440);
    }

    #[test]
    fn an_empty_slot_after_wrap_keeps_the_playing_clips_grid_in_detail() {
        let (workspace, state, view) = playing_scene(
            "wrap",
            vec![
                Command::SetSong {
                    slots: [3, 2]
                        .map(|id| crate::model::SongSlot {
                            scene: SceneId(id),
                            bars: 1,
                        })
                        .into(),
                    looped: true,
                },
                Command::PlaySong,
            ],
        );
        let project = &view.session.project;
        let (track, clip) = project.clip(ClipId(1)).unwrap();
        for tick in [5279, 5280] {
            let (meter, phase) =
                workspace.clip_meter(&state, &view, project, track, clip, (true, tick));
            assert_eq!(phase, Some((tick - 3840) as u32));
            assert_eq!(meter.tick_of_bar(1), 1440);
            assert_eq!(meter.tick_of_bar(2), 5280);
            assert_eq!(meter.bar_of(u64::from(clip.len - 1)), 1);
        }
    }

    fn create_clip_from_scene(replace: bool) {
        use crate::{
            command::{Session, apply_tx},
            conductor,
        };
        use egui::{
            Event, RawInput,
            accesskit::{Action, ActionRequest, NodeId, TreeId, TreeUpdate},
        };
        use std::time::Duration;
        let wait = Duration::from_secs(2);
        let session = apply_tx(
            Session::default(),
            &Transaction {
                author: Author::User,
                at: At::Now,
                label: "Set up".into(),
                cmds: vec![
                    Command::AddTrack {
                        name: "Keys".into(),
                        role: None,
                    },
                    Command::AddScene {
                        name: "Verse".into(),
                    },
                    Command::AddScene {
                        name: "Intro".into(),
                    },
                    Command::SetSong {
                        slots: [2, 1]
                            .map(|id| crate::model::SongSlot {
                                scene: SceneId(id),
                                bars: 1,
                            })
                            .to_vec(),
                        looped: false,
                    },
                    Command::SetMeterChange {
                        bar: 2,
                        num: Some(7),
                        den: Some(8),
                    },
                ],
            },
            0,
        )
        .unwrap()
        .session;
        let (handle, _clock, _thread) = conductor::spawn(session.clone(), Box::new(|_| true));
        let captured = handle.view();
        let mut workspace = workspace(&handle, if replace { "replace" } else { "create" });
        let mut window = WindowState {
            view: super::super::state::View::Scenes,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        kit::font::install(&ctx);
        ctx.enable_accesskit();
        let mut draw = |click: Option<NodeId>| {
            let events = click
                .into_iter()
                .map(|target_node| {
                    Event::AccessKitActionRequest(ActionRequest {
                        action: Action::Click,
                        target_tree: TreeId::ROOT,
                        target_node,
                        data: None,
                    })
                })
                .collect();
            let input = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 800.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| show(ui, &mut window, &mut workspace, &captured));
            out.textures_delta.clear();
            out.platform_output.accesskit_update.unwrap()
        };
        let control = |tree: &TreeUpdate, id: &str| {
            tree.nodes
                .iter()
                .find(|(_, n)| n.author_id() == Some(id))
                .unwrap_or_else(|| panic!("missing {id}"))
                .0
        };
        let tree = draw(None);
        let row = control(&tree, "scene.1.menu");
        assert_eq!(
            tree.nodes
                .iter()
                .find(|(id, _)| *id == row)
                .unwrap()
                .1
                .value(),
            Some("1 bar")
        );
        let cell = control(&tree, "scenes.cell.1.0.select");
        draw(Some(cell));
        // Popups measure their first frame before exposing their contents.
        let tree = draw(None);
        let add = control(&tree, "scene.1.track.0.clip.add");
        if !replace {
            draw(Some(add));
            // The stop follows the create on the conductor before the next UI frame.
            handle
                .submit(Transaction {
                    at: At::Now,
                    author: Author::User,
                    label: "Wait for clip".into(),
                    cmds: vec![Command::Stop],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
            draw(None);
            assert_eq!(
                workspace.selection.focus,
                Selection::Clip(TrackId(0), ClipId(3))
            );
            assert_eq!(
                workspace.selection.origin,
                Some(super::super::selection::Origin::Scene(SceneId(1)))
            );
            let view = handle.view();
            let project = &view.session.project;
            let (track, clip) = project.clip(ClipId(3)).unwrap();
            let (meter, _) = workspace.clip_meter(&window, &view, project, track, clip, (false, 0));
            assert_eq!(meter.tick_of_bar(1), 3360);
            return;
        }
        // Shell has captured the old view. The open completes before the menu
        // handles its click; track, scene and the next free clip ID are reused.
        let replacement = handle
            .open(session, vec![], Author::Api, "Replace")
            .recv_timeout(wait)
            .unwrap();
        assert_ne!(replacement, captured.epoch());
        draw(Some(add));
        let state: State = ctx
            .data_mut(|d| d.get_temp(Id::unique("scenes.view.state")))
            .unwrap();
        let reply = state.pending.unwrap().1.reply.recv_timeout(wait).unwrap();
        assert!(matches!(reply,Err(Refusal::Invalid(reason)) if reason==conductor::REPLACED));
        assert!(handle.view().session.project.tracks[0].clips.is_empty());
        assert!(handle.view().session.project.scenes[0].clips.is_empty());
    }
}
