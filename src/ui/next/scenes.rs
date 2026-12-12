//! Clip launcher. The grid scrolls in two dimensions. Its row labels, track
//! headers and channel strips follow just the axis they share with the cells.
mod cells;
#[cfg(test)]
mod selection_tests;
mod song;
mod strips;
mod track_menu;

use super::{
    Selection, Workspace, kit,
    selection::{Cell, EditSelection, band::Band},
    state::{DragPayload, WindowState},
    tokens as t,
};
use crate::{
    agent::jam::Sections,
    command::{At, Author, Command, Created, Refusal, Transaction},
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

#[derive(Clone, Default)]
struct State {
    epoch: u64,
    pending: Option<crossbeam_channel::Receiver<Result<Done, Refusal>>>,
    error: Option<String>,
    immediate: bool,
    rename: Option<(SceneId, String)>,
    cache: cells::Cache,
    edits: strips::Edits,
    band: Option<Band>,
}

struct Frame<'a> {
    view: &'a View,
    project: &'a Project,
    tick: u64,
    playing: bool,
    sections: Option<Sections>,
    queued_at: Option<Landing>,
    section_at: Option<Landing>,
    owners: BTreeMap<String, String>,
    handle: &'a Handle,
    at: At,
    created: std::cell::RefCell<Option<crossbeam_channel::Receiver<Result<Done, Refusal>>>>,
}

/// The same time is shown in the header, row and cells for a proposal.
struct Landing {
    bar: u64,
    remaining: String,
}

impl Landing {
    fn new(at: u64, now: u64, bars: crate::model::Meter<'_>) -> Self {
        let (num, den) = bars.signature_at(now);
        let bar = crate::model::bar_ticks(num, den);
        Self {
            bar: bars.bar_of(at) + 1,
            remaining: if at > now {
                format!("in {}", super::preview::countdown(at - now, bar, num))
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

impl Frame<'_> {
    fn create_clip(&self, track: &Track, scene: Option<&Scene>) {
        let clip = ClipId(self.view.session.project.next_id);
        let mut cmds = vec![Command::AddClip {
            track: track.id,
            name: None,
            bars: None,
            notes: None,
            launch: Some(false),
        }];
        if let Some(s) = scene {
            cmds.push(Command::SetSceneClip {
                scene: s.id,
                track: track.id,
                clip: Some(clip),
            });
        }
        // Refuse the whole edit if a concurrent creator has consumed this ID.
        let result = self.handle.submit_expecting(
            Transaction {
                author: Author::User,
                at: At::Now,
                label: "Add clip".into(),
                cmds,
            },
            vec![Created::Clip(clip)],
            self.view.epoch(),
        );
        self.created.replace(Some(result));
    }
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
    /// A bar of the project's time signature, as clips count them.
    fn bar(&self) -> u64 {
        u64::from(self.project.tempo.bar_ticks())
    }
    fn current_slot(&self) -> Option<usize> {
        let song = self.view.session.perf.song.as_ref()?;
        (self.playing && !song.timeline && self.tick >= song.start)
            .then(|| {
                (self.project.song).slot_at(self.project.meter().bar_of(self.tick - song.start))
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

fn with_previews<'a, T: Clone>(
    current: &'a [T],
    future: Option<&[T]>,
) -> std::borrow::Cow<'a, [T]> {
    match future {
        Some(extra) if !extra.is_empty() => std::borrow::Cow::Owned([current, extra].concat()),
        _ => std::borrow::Cow::Borrowed(current),
    }
}

pub(super) fn show(
    ui: &mut Ui,
    window: &mut WindowState,
    workspace: &mut Workspace,
    frame_view: &Arc<View>,
) {
    let id = Id::unique("scenes.view.state");
    let mut state: State = ui.data_mut(|d| d.remove_temp(id)).unwrap_or_default();
    let (playing, tick) = workspace.handle.clock();
    let project = frame_view.project_at(tick);
    if state.epoch != frame_view.epoch() {
        state = State {
            epoch: frame_view.epoch(),
            ..State::default()
        };
    } else if let Some(result) = state.pending.as_ref().and_then(|r| r.try_recv().ok()) {
        state.pending = None;
        match result {
            Ok(done) => {
                // Publication precedes the reply, but can follow this frame's snapshot.
                let current = workspace.handle.view();
                if current.epoch() == frame_view.epoch()
                    && let Some(Created::Clip(id)) = done.created.first()
                    && let Some((track, _)) = current.session.project.clip(*id)
                {
                    let scene = current
                        .session
                        .project
                        .scenes
                        .iter()
                        .find(|s| s.clips.get(&track.id) == Some(id));
                    workspace.selection.cell(
                        Cell {
                            track: track.id,
                            clip: *id,
                            scene: scene.map(|s| s.id),
                        },
                        false,
                    );
                    window.detail = true;
                }
            }
            Err(err) => state.error = Some(err.to_string()),
        }
    }
    state.cache.refresh(frame_view, project);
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
    let tick = tick as u64;
    let pending = frame_view
        .upcoming
        .as_ref()
        .filter(|u| u.landing_bar > tick);
    let bars = project.bars(&frame_view.session.perf);
    let queued_at = pending.map(|u| Landing::new(u.landing_bar, tick, bars));
    let section_at = sections.as_ref().filter(|s| s.next.is_some()).map(|s| {
        let at = bars.tick_of_bar(u64::from(s.switch_bar));
        Landing::new(at, tick, bars)
    });
    let handle = &workspace.handle;
    let add_track = || {
        handle.user(
            "Add track",
            Command::AddTrack {
                name: format!("Track {}", project.tracks.len() + 1),
                role: None,
            },
        );
    };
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
            add_track();
        }
        let song = ui.menu_button("Song chain", |ui| {
            song::menu(ui, project, frame_view, playing, tick, handle)
        });
        named(song.response, "song.chain");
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
    });
    let frame = Frame {
        view: frame_view,
        project,
        playing,
        tick,
        sections,
        queued_at,
        section_at,
        owners,
        handle,
        created: Default::default(),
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
    let strip_height = t::SCENE_STRIP_HEIGHT
        .min((avail.bottom() - top - t::CLIP_HEIGHT - t::SPACE_SM).max(t::ROW_HEIGHT));
    let bottom = (avail.bottom() - strip_height).max(top);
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
    let columns = with_previews(
        &project.tracks,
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
            ui.set_min_size(vec2(pitch * (n + 1) as f32, row * rows.len() as f32));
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
                        } else if let Some(band) = Band::start(&response, origin) {
                            state.band = Some(band);
                        } else if response.clicked() {
                            workspace.selection.scene_cursor(track.id, scene.id);
                        }
                    }
                }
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
            (origin, visible_rows, tracks)
        });
    let (origin, visible_rows, tracks) = scrolled.inner;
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
            cells::dashed(&band, full, if agent { t::AGENT } else { t::TEXT_MUTED });
        }
    }
    let corner = Rect::from_min_max(avail.min, pos2(split - t::SPACE_XS, top));
    ui.painter_at(corner).text(
        corner.left_center() + egui::Vec2::X * t::SPACE_SM,
        egui::Align2::LEFT_CENTER,
        "Scenes",
        egui::FontId::proportional(t::CAPTION),
        t::TEXT_MUTED,
    );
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
    let tile_x = origin.x + n as f32 * pitch;
    let tile_rect = Rect::from_min_max(
        pos2(tile_x, avail.top()),
        pos2(tile_x + t::SCENE_TRACK_WIDTH, top - t::SPACE_XS),
    );
    if right.intersects(tile_rect) {
        let mut tile_ui = child(ui, "add track tile", tile_rect, right);
        let tile = named(
            tile_ui.put(
                tile_rect,
                egui::Button::new("+  Add track")
                    .corner_radius(t::RADIUS_INNER)
                    .fill(t::PANEL),
            ),
            "scenes.track.add",
        );
        if tile.clicked() {
            add_track();
        }
    }
    for ti in tracks {
        let track = &columns[ti];
        let x = origin.x + ti as f32 * pitch;
        let heading = Rect::from_min_max(pos2(x, avail.top()), pos2(x + pitch - t::SPACE_XS, top));
        let mut header = child(ui, ("header", track.id), heading, right);
        if let Some(at) = frame
            .queued_at
            .as_ref()
            .filter(|_| ti >= project.tracks.len())
        {
            named(
                header.label(format!("{} · {at}", track.name)),
                &format!("track.{}.preview", track.id.0),
            );
            continue;
        }
        let selected = matches!(workspace.selection.focus,Selection::Track(id)|Selection::Clip(id,_) if id==track.id);
        let head = heading.with_max_y(top - t::SPACE_XS);
        let chip = track_header(&header, head, track, selected, &frame, &mut select);
        super::receive_track_plugin(&chip, project, track.id, &workspace.engine, handle);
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
        if selected {
            ui.painter_at(right).rect_stroke(
                rect,
                t::RADIUS_INNER,
                egui::Stroke::new(t::HAIRLINE, t::TEXT_MUTED),
                egui::StrokeKind::Inside,
            );
        }
    }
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
        state.pending = Some(pending);
        state.error = None;
    }
    ui.advance_cursor_after_rect(avail);
    ui.data_mut(|d| d.insert_temp(id, state));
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
    let title = Rect::from_min_max(
        pos2(swatch.right() + t::SPACE_SM, head.top()),
        menu_rect.left_bottom(),
    );
    p.with_clip_rect(p.clip_rect().intersect(title)).text(
        title.left_center(),
        egui::Align2::LEFT_CENTER,
        &track.name,
        egui::FontId::proportional(t::BODY),
        t::TEXT,
    );
    chip.dnd_set_drag_payload(DragPayload::Track(track.id));
    chip.context_menu(|ui| track_menu::show(ui, frame, track, select));
    let menu_id = format!("track.{}.menu", track.id.0);
    let menu = named(
        header.interact(
            menu_rect,
            header.make_persistent_id(&menu_id),
            egui::Sense::click(),
        ),
        &menu_id,
    );
    menu.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} menu", track.name))
    });
    let popup = egui::Popup::menu(&menu);
    if header.rect_contains_pointer(head) || menu.has_focus() || popup.is_open() {
        p.text(
            menu_rect.center(),
            egui::Align2::CENTER_CENTER,
            "⋯",
            egui::FontId::proportional(t::BODY),
            t::TEXT,
        );
    }
    popup.show(|ui| track_menu::show(ui, frame, track, select));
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
        use crate::{
            agent,
            api::EngineApi,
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
                        name: "Intro".into(),
                    },
                ],
            },
            0,
        )
        .unwrap()
        .session;
        let (handle, _clock, _thread) = conductor::spawn(session.clone(), Box::new(|_| true));
        let captured = handle.view();
        let data = std::env::temp_dir().join(format!("km-scene-frame-{}", std::process::id()));
        let engine = EngineApi::default();
        let agent = agent::spawn_with(
            handle.clone(),
            engine.registry.clone(),
            agent::scripted_models(vec![], vec![]),
            agent::outside::Outside::new(None, data).without_provider(),
        );
        let mut workspace = Workspace {
            handle: handle.in_epoch(captured.epoch()),
            engine,
            agent,
            selection: Default::default(),
            clipboard: Default::default(),
            gallery: Default::default(),
            studio: Default::default(),
            timeline: Default::default(),
            browser: Default::default(),
            editors: Default::default(),
            devices: Default::default(),
            band: Default::default(),
        };
        let mut window = WindowState::default();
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
        let cell = control(&tree, "scenes.cell.1.0.select");
        draw(Some(cell));
        // Popups measure their first frame before exposing their contents.
        let tree = draw(None);
        let add = control(&tree, "scene.1.track.0.clip.add");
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
        let reply = state.pending.unwrap().recv_timeout(wait).unwrap();
        assert!(matches!(reply,Err(Refusal::Invalid(reason)) if reason==conductor::REPLACED));
        assert!(handle.view().session.project.tracks[0].clips.is_empty());
        assert!(handle.view().session.project.scenes[0].clips.is_empty());
    }
}
