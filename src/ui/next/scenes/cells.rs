use super::super::clip_meter::{ClipMeter, active_pass, scene_meter};
use super::*;
use crate::{command::Author, model::LockTarget};
use egui::{Align2, FontId, Role, Sense, Shape, Stroke, StrokeKind, WidgetInfo};

#[cfg(test)]
mod launch_tests;

#[derive(Clone)]
struct CellLaunch {
    cell: Cell,
    allocation: Arc<()>,
}

impl PartialEq for CellLaunch {
    fn eq(&self, other: &Self) -> bool {
        self.cell == other.cell && Arc::ptr_eq(&self.allocation, &other.allocation)
    }
}

impl CellLaunch {
    fn submit(self, frame: &Frame<'_>) {
        let tx = frame.launch_transaction(
            "Launch clip",
            Command::LaunchClip {
                clip: self.cell.clip,
            },
        );
        frame.handle.submit_checked(
            frame.view.epoch(),
            tx,
            "The scene cell changed",
            move |project| {
                self.cell
                    .clip_in(project)
                    .is_some_and(|clip| Arc::ptr_eq(&self.allocation, &clip.allocation))
            },
        );
    }
}

#[derive(Clone, Default)]
struct Miniature {
    source: Weak<Clip>,
    segments: Vec<(f32, f32, f32)>,
}

impl Miniature {
    fn rebuild(&mut self, clip: &Arc<Clip>) {
        self.source = Arc::downgrade(clip);
        self.segments.clear();
        let min = clip.notes.iter().map(|n| n.pitch).min().unwrap_or(0);
        let max = clip.notes.iter().map(|n| n.pitch).max().unwrap_or(min);
        let ticks = clip.len.max(1) as f32;
        // Keep at most one segment per horizontal/pitch bin in a miniature;
        // dense chords need no more paint than the space can resolve.
        let mut bins = BTreeMap::new();
        for n in clip.notes.iter() {
            let x = (n.start as f32 / ticks).clamp(0.0, 1.0);
            let end = (n.start.saturating_add(n.len) as f32 / ticks).clamp(x, 1.0);
            let y = if max == min {
                0.5
            } else {
                f32::from(max - n.pitch) / f32::from(max - min)
            };
            let extent = bins
                .entry(((x * 48.0) as u8, (y * 8.0) as u8))
                .or_insert((x, end, y));
            extent.1 = extent.1.max(end);
        }
        self.segments.extend(bins.into_values());
    }
}

/// Normalized note segments. Unchanged clips share their Arc between conductor
/// snapshots, even when another track or the transport changes.
#[derive(Clone, Default)]
pub(super) struct Cache {
    view: Weak<View>,
    notes: BTreeMap<ClipId, [Miniature; 2]>,
    #[cfg(test)]
    miniature_rebuilds: usize,
    previews: BTreeMap<(SceneId, TrackId), Option<Arc<Clip>>>,
    pub(super) authors: String,
    pub future_rows: Vec<Arc<Scene>>,
    pub future_columns: Vec<Arc<Track>>,
}
impl Cache {
    pub fn refresh(&mut self, view: &Arc<View>, audible: &Project) {
        if self.view.ptr_eq(&Arc::downgrade(view)) {
            return;
        }
        self.view = Arc::downgrade(view);
        self.notes
            .retain(|_, pair| pair.iter().any(|m| m.source.strong_count() > 0));
        self.previews.clear();
        self.future_rows.clear();
        self.future_columns.clear();
        self.authors.clear();
        let Some(up) = &view.upcoming else { return };
        self.future_rows.extend(
            up.project
                .scenes
                .iter()
                .filter(|s| audible.scene(s.id).is_none())
                .cloned(),
        );
        self.future_columns.extend(
            up.project
                .tracks
                .iter()
                .filter(|t| audible.track(t.id).is_none())
                .cloned(),
        );
        self.authors = up
            .authors
            .iter()
            .filter_map(|a| match a {
                Author::Agent(name) => Some(name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", ");
        for scene in &up.project.scenes {
            let previous = audible.scene(scene.id);
            for (&track, &id) in &scene.clips {
                let next = up
                    .project
                    .track(track)
                    .and_then(|t| t.clips.iter().find(|c| c.id == id));
                let old = previous
                    .and_then(|s| s.clips.get(&track))
                    .and_then(|id| audible.track(track)?.clips.iter().find(|c| c.id == *id));
                if let Some(clip) = next
                    && !old.is_some_and(|c| Arc::ptr_eq(c, clip))
                {
                    self.previews.insert((scene.id, track), Some(clip.clone()));
                }
            }
            if let Some(old) = previous {
                for &track in old.clips.keys().filter(|t| !scene.clips.contains_key(t)) {
                    self.previews.insert((scene.id, track), None);
                }
            }
        }
    }

    fn miniature(&mut self, clip: &Arc<Clip>) -> &[(f32, f32, f32)] {
        let [recent, other] = self.notes.entry(clip.id).or_default();
        let source = Arc::as_ptr(clip);
        if recent.source.as_ptr() != source {
            // The audible and upcoming snapshots can have different notes for the same ID.
            std::mem::swap(recent, other);
            if recent.source.as_ptr() != source {
                recent.rebuild(clip);
                #[cfg(test)]
                {
                    self.miniature_rebuilds += 1;
                }
            }
        }
        &recent.segments
    }
}

fn action(ui: &Ui, rect: Rect, id: &str, label: &str, selected: bool) -> Response {
    let r = ui.interact(rect, ui.make_persistent_id(id), Sense::click_and_drag());
    name_action(r, id, label, selected)
}

fn name_action(r: Response, id: &str, label: &str, selected: bool) -> Response {
    r.widget_info(|| WidgetInfo::selected(Role::Button, r.enabled(), selected, label));
    named(r, id)
}

fn readout(ui: &Ui, rect: Rect, id: &str, role: Role, label: &str, value: &str) -> Response {
    let r = ui.interact(rect, ui.make_persistent_id(id), Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(role, true, label));
    r.ctx.accesskit_node_builder(r.id, |node| {
        node.set_label(label);
        node.set_value(value);
    });
    named(r, id)
}

/// Leave room for adjacent badges and expose an elided title on hover.
fn paint_title(ui: &Ui, rect: Rect, top: f32, text: &str, size: f32, color: Color32, r: &Response) {
    let painter = ui.painter_at(rect);
    let mut job = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::proportional(size),
        color,
    );
    job.wrap.max_rows = 1;
    job.wrap.max_width = rect.width();
    let galley = painter.layout_job(job);
    if galley.elided {
        r.clone().on_hover_text(text);
    }
    let pos = pos2(rect.left(), top - galley.size().y * 0.5);
    painter.galley(pos, galley, color);
}

fn badge(ui: &Ui, title: &mut Rect, y: f32, text: String, color: Color32, pill: bool) -> Rect {
    let galley = ui
        .painter()
        .layout_no_wrap(text, FontId::monospace(t::CAPTION), color);
    let right = pos2(title.right(), y);
    let badge = Rect::from_center_size(
        right - egui::Vec2::X * (galley.size().x * 0.5 + t::SPACE_XS),
        galley.size() + egui::Vec2::X * (t::SPACE_XS * 2.0),
    );
    if pill {
        ui.painter().rect_filled(badge, t::RADIUS_PILL, t::CONTROL);
    }
    ui.painter()
        .galley(badge.center() - galley.size() * 0.5, galley, color);
    title.max.x = (badge.left() - t::SPACE_XS).max(title.left());
    badge
}

fn miniature(
    ui: &Ui,
    rect: Rect,
    id: &str,
    track: &Track,
    clip: &Arc<Clip>,
    cache: &mut Cache,
    color: Color32,
) {
    if let Some(audio) = track.playback_audio(clip) {
        let waveform = crate::ui::next::waveform::Waveform::new(audio, clip.len);
        let text = if waveform.is_some() {
            "Audio waveform"
        } else {
            "Missing audio"
        };
        readout(ui, rect, id, Role::Image, &clip.name, text);
        if let Some(wave) = waveform {
            wave.overview(&ui.painter_at(rect), rect, color, false);
        } else {
            ui.painter_at(rect).text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(t::CAPTION),
                t::METER_HOT,
            );
        }
        return;
    }
    readout(
        ui,
        rect,
        id,
        Role::Image,
        &format!("Notes in {}", clip.name),
        &format!(
            "{} {}",
            clip.notes.len(),
            if clip.notes.len() == 1 {
                "note"
            } else {
                "notes"
            }
        ),
    );
    for &(x, end, y) in cache.miniature(clip) {
        let a = pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        );
        let b = pos2(
            (rect.left() + end * rect.width()).max(a.x + t::STROKE_WIDTH),
            a.y,
        );
        ui.painter()
            .line_segment([a, b], Stroke::new(t::STROKE_WIDTH, color));
    }
}

fn triangle(ui: &Ui, rect: Rect, color: Color32, filled: bool) {
    let c = rect.center();
    let w = t::SPACE_XS;
    let points = vec![
        c + vec2(-w, -w * 1.5),
        c + vec2(w * 1.5, 0.0),
        c + vec2(-w, w * 1.5),
    ];
    let stroke = Stroke::new(t::STROKE_WIDTH, color);
    if filled {
        ui.painter()
            .add(Shape::convex_polygon(points, color, Stroke::NONE));
    } else {
        ui.painter().add(Shape::closed_line(points, stroke));
    }
}

/// The last row scrolls with the cells but always appends to the live project.
pub(super) fn add(ui: &Ui, rect: Rect, frame: &Frame<'_>, track: Option<&Track>) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let (id, label) = match track {
        Some(track) => (
            format!("track.{}.scene-clip.add", track.id.0),
            format!("Add a clip on {} in a new scene", track.name),
        ),
        None => ("scene.add".into(), "Add an empty scene".into()),
    };
    let r = ui.interact(rect, ui.make_persistent_id(&id), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, r.enabled(), &label));
    let r = named(r, &id).on_hover_text(label);
    let active = r.hovered() || r.has_focus();
    kit::dashed(
        ui,
        rect,
        if active {
            t::TEXT_MUTED
        } else {
            t::LINE_STRONG
        },
    );
    ui.painter_at(rect).text(
        rect.center(),
        Align2::CENTER_CENTER,
        "+",
        FontId::proportional(t::ICON_SIZE),
        if active { t::TEXT } else { t::TEXT_MUTED },
    );
    if kit::clicked_on(&r, (frame.view.epoch(), frame.project.rev)) {
        match track {
            Some(track) => frame.create_clip(track, create::Destination::NewScene, None),
            None => frame
                .handle
                .user("Add scene", create::new_scene(frame.project)),
        }
    }
}

fn recording_slot(
    ui: &Ui,
    body: Rect,
    id: &str,
    frame: &Frame,
    track: TrackId,
    pass: &Arc<crate::model::ScenePass>,
) {
    let shared = frame.handle.shared();
    let ink = t::METER_CLIP;
    let painter = ui.painter_at(body);
    let area = body.shrink(t::SPACE_SM);
    if let Some(count) = shared.metronome.progress(std::time::Instant::now()) {
        let text = format!(
            "Count-in  {}/{} · {}/{}",
            count.bar, count.bars, count.beat, count.beats
        );
        painter.text(
            area.center(),
            Align2::CENTER_CENTER,
            &text,
            FontId::proportional(t::BODY),
            ink,
        );
        readout(
            ui,
            body,
            &format!("{id}.recording"),
            Role::Label,
            "Count-in",
            &text,
        );
        return;
    }
    let playing = pass.slots[&track].playing.as_ref();
    let start = playing.map_or(pass.start, |(_, start)| *start);
    let elapsed = frame.tick.saturating_sub(start);
    let bar = crate::model::bar_ticks(frame.project.tempo.num, frame.project.tempo.den);
    let (label, length) = match playing {
        None => ("Recording", (elapsed / u64::from(bar) + 1) * u64::from(bar)),
        Some((clip, _)) => (
            if pass.settings.replace {
                "Replacing"
            } else {
                "Overdub"
            },
            u64::from(clip.len),
        ),
    };
    let x = |tick: u64| area.left() + area.width() * (tick % length) as f32 / length as f32;
    let graph = area
        .with_min_y(body.top() + t::SPACE_XL)
        .with_max_y(area.bottom() - t::SPACE_XS);
    let draft = shared.recording.draft(pass);
    let peaks = draft.as_ref().and_then(|d| d.peaks.get(&track));
    if let Some(peaks) = peaks {
        for peak in peaks {
            let radius = (peak.level.min(1.) * graph.height() * 0.45).max(t::HAIRLINE);
            let center = graph.center().y;
            painter.vline(
                x(peak.at.saturating_sub(start)),
                (center - radius)..=(center + radius),
                Stroke::new(t::STROKE_WIDTH, ink),
            );
        }
    }
    let notes = draft
        .as_ref()
        .and_then(|d| d.notes.get(&track))
        .map_or(&[][..], Vec::as_slice);
    let low = notes.iter().map(|n| n.key).min().unwrap_or(0);
    let high = notes.iter().map(|n| n.key).max().unwrap_or(0);
    for note in notes {
        let y = if low == high {
            graph.center().y
        } else {
            graph.bottom() - graph.height() * f32::from(note.key - low) / f32::from(high - low)
        };
        let left = x(note.start.saturating_sub(start));
        let duration = note.end.unwrap_or(frame.tick).saturating_sub(note.start);
        let width = (duration as f32 / length as f32 * area.width()).max(t::STROKE_WIDTH);
        painter.line_segment(
            [pos2(left, y), pos2((left + width).min(graph.right()), y)],
            Stroke::new(t::STROKE_WIDTH, ink),
        );
    }
    painter.text(
        area.left_top(),
        Align2::LEFT_TOP,
        label,
        FontId::proportional(t::CAPTION),
        ink,
    );
    painter.line_segment(
        [area.left_bottom(), pos2(x(elapsed), area.bottom())],
        Stroke::new(t::STROKE_WIDTH, ink),
    );
    let detail = match peaks {
        Some(p) if p.iter().any(|v| v.level > 0.001) => "Audio signal".to_owned(),
        Some(_) => "Audio silence".to_owned(),
        None => format!("{} notes", notes.len()),
    };
    readout(
        ui,
        body,
        &format!("{id}.recording"),
        Role::Label,
        label,
        &detail,
    );
}

#[derive(Clone)]
struct GroupLaunch {
    group: crate::library::Destination,
    scene: Arc<()>,
    cells: Vec<CellLaunch>,
}

impl PartialEq for GroupLaunch {
    fn eq(&self, other: &Self) -> bool {
        self.group == other.group
            && Arc::ptr_eq(&self.scene, &other.scene)
            && self.cells == other.cells
    }
}

fn playing_cells(scene: &Scene, members: &[Arc<Track>]) -> Vec<CellLaunch> {
    members
        .iter()
        .filter_map(|track| {
            let clip = *scene.clips.get(&track.id)?;
            let assigned = track.clips.iter().find(|c| c.id == clip)?;
            Some(CellLaunch {
                cell: Cell {
                    track: track.id,
                    scene: Some(scene.id),
                    clip,
                },
                allocation: assigned.allocation.clone(),
            })
        })
        .collect()
}

pub(super) fn group(
    ui: &Ui,
    rect: Rect,
    scene: &Scene,
    group: &Track,
    frame: &Frame,
    members: &[Arc<Track>],
) {
    let cells = playing_cells(scene, members);
    let id = format!("scenes.group.{}.{}", scene.id.0, group.id.0);
    let color = color(group);
    let paint = ui.painter_at(rect);
    paint.rect_filled(rect, t::RADIUS_INNER, color.gamma_multiply(0.15));
    if cells.is_empty() {
        return;
    }
    let label = format!(
        "Launch {} in {} · {} clips",
        group.name,
        scene.name,
        cells.len()
    );
    let active = frame.playing
        && cells.iter().all(|c| {
            frame
                .view
                .active_at(c.cell.track, frame.tick)
                .is_some_and(|a| a.clip == c.cell.clip)
        });
    let button = action(ui, rect, &id, &label, active).on_hover_text(&label);
    let center = pos2(rect.left() + t::SPACE_LG, rect.center().y);
    triangle(
        ui,
        Rect::from_center_size(center, egui::Vec2::splat(t::BUTTON_HEIGHT)),
        color,
        active || button.hovered(),
    );
    let bars = rect
        .shrink(t::SPACE_SM)
        .with_min_x(rect.left() + t::BUTTON_HEIGHT);
    let pitch = (bars.height() / cells.len() as f32).min(t::SPACE_SM);
    let mut y = bars.center().y - pitch * cells.len() as f32 / 2.;
    for cell in &cells {
        let tr = frame.project.track(cell.cell.track).unwrap();
        let strip = Rect::from_min_size(
            pos2(bars.left(), y),
            vec2(bars.width(), (pitch - t::HAIRLINE).max(t::HAIRLINE)),
        );
        paint.rect_filled(strip, t::RADIUS_MARKER, super::color(tr));
        y += pitch;
    }
    let target = GroupLaunch {
        group: crate::library::Destination::new(group),
        scene: scene.allocation.clone(),
        cells,
    };
    if let Some(pressed) = kit::clicked_target(&button, frame.view.epoch(), target) {
        let scene_id = scene.id;
        let group_id = group.id;
        let mut cmds = pressed
            .cells
            .iter()
            .map(|c| Command::LaunchClip { clip: c.cell.clip })
            .collect::<Vec<_>>();
        if !frame.playing {
            cmds.push(Command::Play);
        }
        let tx = Transaction {
            label: "Launch group".into(),
            cmds,
            author: Author::User,
            at: frame.at,
        };
        frame.handle.submit_checked(
            frame.view.epoch(),
            tx,
            "The group or its scene changed",
            move |p| {
                if !pressed.group.matches(p) {
                    return false;
                }
                let Some(scene) = p.scene(scene_id) else {
                    return false;
                };
                let span = p.track_tree()[&group_id].range.clone();
                Arc::ptr_eq(&pressed.scene, &scene.allocation)
                    && playing_cells(scene, &p.tracks[span.start + 1..span.end]) == pressed.cells
            },
        );
    }
}

pub(super) fn draw(
    ui: &mut Ui,
    rect: Rect,
    scene: &Scene,
    track: &Track,
    frame: &Frame,
    cache: &mut Cache,
    selection: &EditSelection,
) -> Option<(Response, Option<Cell>)> {
    let id = format!("scenes.cell.{}.{}", scene.id.0, track.id.0);
    let ui = child(ui, &id, rect, rect);
    let future = frame
        .view
        .upcoming
        .as_ref()
        .is_some_and(|u| u.landing_bar > frame.tick)
        && (frame.project.scene(scene.id).is_none() || frame.project.track(track.id).is_none());
    let id_clip = if future {
        None
    } else {
        scene.clips.get(&track.id).copied()
    };
    let current = id_clip.and_then(|id| track.clips.iter().find(|c| c.id == id));
    let up = frame
        .view
        .upcoming
        .as_ref()
        .filter(|u| u.landing_bar > frame.tick);
    let prepared = up
        .and_then(|_| cache.previews.get(&(scene.id, track.id)))
        .cloned();
    let change = prepared.as_ref();
    let display = if future {
        change.and_then(Option::as_ref)
    } else {
        current
    };
    // A proposed assignment shares a grid cell with the landed clip, but has
    // its own read-only area. The landed miniature and controls keep their clip.
    let mut rect = rect;
    let replacement = !future && change.is_some();
    if let Some(pending) = change.filter(|_| replacement)
        && let Some(at) = &frame.queued_at
    {
        let bar = rect.with_min_y(if current.is_some() {
            rect.bottom() - t::SPACE_XL
        } else {
            rect.top() + t::SPACE_LG
        });
        rect.max.y = bar.top();
        let name = pending
            .as_ref()
            .map_or("Leave playing", |c| c.name.as_str());
        let label = format!("{} · {} · {name}", scene.name, track.name);
        let author = if cache.authors.is_empty() {
            "Prepared"
        } else {
            &cache.authors
        };
        let details = format!("{author} · {at}");
        let node = readout(
            &ui,
            bar,
            &format!("{id}.preview"),
            Role::Label,
            &label,
            &details,
        );
        let agent = !cache.authors.is_empty();
        let ink = color(track);
        let text = if agent { t::AGENT_TEXT } else { t::TEXT };
        let outline = if agent { t::AGENT } else { ink };
        ui.painter().rect_filled(bar, t::RADIUS_SMALL, t::CONTROL);
        ui.painter().rect_stroke(
            bar,
            t::RADIUS_SMALL,
            Stroke::new(t::HAIRLINE, outline),
            StrokeKind::Inside,
        );
        let mut title = bar.shrink2(egui::Vec2::X * t::SPACE_XS);
        let line = bar.top() + t::SPACE_SM;
        if agent {
            ui.painter().circle_filled(
                pos2(title.left() + t::SPACE_XS, line),
                t::STROKE_WIDTH,
                outline,
            );
            title.min.x += t::SPACE_SM;
        }
        badge(&ui, &mut title, line, at.remaining.clone(), text, false);
        paint_title(
            &ui,
            title,
            line,
            &format!("Next · {name}"),
            t::CAPTION,
            text,
            &node,
        );
        if let Some(clip) = pending {
            let mini = Rect::from_min_max(
                bar.left_top() + vec2(t::SPACE_SM, t::SPACE_LG),
                bar.right_bottom() - vec2(t::SPACE_SM, t::SPACE_XS),
            );
            miniature(
                &ui,
                mini,
                &format!("{id}.preview.miniature"),
                track,
                clip,
                cache,
                ink,
            );
        }
    }
    let active = current.and_then(|clip| {
        active_pass(
            frame.view,
            frame.project,
            track,
            clip,
            frame.playing,
            frame.tick,
        )
    });
    let queued = up.filter(|u| {
        u.performance
            .active
            .get(&track.id)
            .is_some_and(|a| Some(a.clip) == id_clip && a.launch == u.landing_bar)
    });
    let next = frame
        .sections
        .as_ref()
        .filter(|s| !replacement && s.next == Some(scene.id));
    let owner = track.owner.as_deref();
    let owed = next.filter(|s| owner.is_some_and(|n| s.owed.iter().any(|a| a == n)));
    let progress = active.zip(current).map(|(pass, clip)| {
        format!(
            "{}/{}",
            pass.meter.bar_of(u64::from(pass.phase)) + 1,
            pass.meter.bar_of(u64::from(clip.len - 1)) + 1
        )
    });
    let message = if let Some(at) = frame
        .queued_at
        .as_ref()
        .filter(|_| future && change.is_some())
    {
        let label = if cache.authors.is_empty() {
            "Prepared"
        } else {
            &cache.authors
        };
        format!("{label} · {at}")
    } else if let Some(at) = frame.queued_at.as_ref().filter(|_| queued.is_some()) {
        format!("Queued · {at}")
    } else if let Some(at) = frame.section_at.as_ref().filter(|_| next.is_some()) {
        if owed.is_some() {
            format!("{} owes this · {at}", owner.unwrap_or("Player"))
        } else if display.is_some() {
            format!("Ready · {at}")
        } else {
            String::new()
        }
    } else if let Some(position) = &progress {
        format!("Playing · {position}")
    } else {
        String::new()
    };
    let cell = current.map(|c| Cell {
        track: track.id,
        scene: Some(scene.id),
        clip: c.id,
    });
    let selected = match cell {
        Some(target) => selection.has_cell(target),
        None => {
            !future
                && selection.cursor
                    == Some(super::super::selection::Cursor::Scene(track.id, scene.id))
        }
    };
    let locked = frame.project.is_locked(LockTarget::Track(track.id))
        || id_clip.is_some_and(|c| frame.project.is_locked(LockTarget::Clip(c)));
    let ink = color(track);
    let agent = (future && change.is_some() && !cache.authors.is_empty()) || next.is_some();
    let accent = if agent { t::AGENT } else { ink };
    let fill = if display.is_none() {
        t::GROUND
    } else {
        t::RAISED.lerp_to_gamma(accent, if active.is_some() { 0.27 } else { 0.13 })
    };
    ui.painter().rect_filled(rect, t::RADIUS_MEDIUM, fill);
    let mut body = rect;
    let perf = &frame.view.session.perf;
    let pass = perf
        .scene_pass
        .as_ref()
        .filter(|pass| !future && pass.scene == scene.id && pass.slots.contains_key(&track.id));
    let armed = !future && perf.armed(track.id) && display.is_none();
    let name = display.map_or("Empty", |c| c.name.as_str());
    if let Some(c) = current {
        let play = Rect::from_min_max(rect.min, pos2(rect.left() + t::SPACE_XL, rect.bottom()));
        let launch_id = format!("{id}.launch");
        let target = CellLaunch {
            cell: Cell {
                scene: Some(scene.id),
                track: track.id,
                clip: c.id,
            },
            allocation: Arc::clone(&c.allocation),
        };
        // A fresh allocation gets its own pointer target even when Undo reused its clip ID.
        let widget = ui.make_persistent_id((
            &launch_id,
            frame.view.epoch(),
            c.id,
            Arc::as_ptr(&target.allocation),
        ));
        let r = name_action(
            ui.interact(play, widget, Sense::click_and_drag()),
            &launch_id,
            &format!("Launch {}", c.name),
            active.is_some(),
        );
        let glyph = play.with_max_y(rect.top() + t::SPACE_XL);
        triangle(&ui, glyph, ink, active.is_some());
        if let Some(pressed) = kit::clicked_target(&r, frame.view.epoch(), target) {
            pressed.submit(frame);
        }
        body.min.x = play.right();
    }
    let label = format!("{} · {} · {name}", scene.name, track.name);
    let r = if future {
        let r = ui.interact(body, ui.make_persistent_id(&id), Sense::hover());
        r.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
        named(r, &format!("{id}.preview"))
    } else {
        action(&ui, body, &format!("{id}.select"), &label, selected)
    };
    let state = if message.is_empty() {
        if locked {
            "Locked"
        } else if display.is_some() {
            "Stopped"
        } else {
            "Empty"
        }
    } else {
        &message
    };
    r.ctx.accesskit_node_builder(r.id, |node| {
        node.set_label(&label);
        if locked && !message.is_empty() {
            node.set_value(format!("{state} · Locked"));
        } else {
            node.set_value(state);
        }
    });
    if selected || r.has_focus() || queued.is_some() || (future && change.is_some()) {
        ui.painter().rect_stroke(
            rect,
            t::RADIUS_MEDIUM,
            Stroke::new(
                t::STROKE_WIDTH,
                if selected || r.has_focus() {
                    t::TEXT
                } else {
                    accent
                },
            ),
            StrokeKind::Inside,
        );
    } else if owed.is_some() {
        kit::dashed(&ui, rect, accent);
    }
    let when = if (future && change.is_some()) || queued.is_some() {
        frame.queued_at.as_ref()
    } else {
        frame
            .section_at
            .as_ref()
            .filter(|_| next.is_some() && display.is_some())
    };
    let mut title = rect.shrink2(egui::Vec2::X * t::SPACE_SM);
    if current.is_some() {
        title.min.x = body.left();
    }
    let top = rect.top() + t::SPACE_MD;
    let badge_text = when.map(|at| at.remaining.clone()).or(progress);
    if let Some(text) = badge_text.filter(|_| pass.is_none()) {
        let color = if agent { t::AGENT_TEXT } else { t::TEXT_MUTED };
        badge(&ui, &mut title, top, text, color, when.is_some());
    }
    if locked {
        let lock = badge(&ui, &mut title, top, "locked".into(), t::TEXT_MUTED, false);
        readout(
            &ui,
            lock,
            &format!("{id}.locked"),
            Role::Label,
            "Locked",
            "Locked",
        );
    }
    if display.is_some() && pass.is_none() {
        paint_title(&ui, title, top, name, t::BODY, t::TEXT, &r);
    } else if owed.is_some() {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            format!("{} owes this", owner.unwrap_or("Player")),
            FontId::proportional(t::CAPTION),
            t::AGENT_TEXT,
        );
    } else if change.is_none() && pass.is_none() {
        if armed {
            ui.painter().circle_stroke(
                rect.center(),
                t::SPACE_SM,
                Stroke::new(t::STROKE_WIDTH, t::METER_CLIP),
            );
            r.ctx
                .accesskit_node_builder(r.id, |node| node.set_value("Armed"));
        } else {
            ui.painter()
                .circle_filled(rect.center(), t::STROKE_WIDTH, t::LINE_STRONG);
        }
    }
    if let Some(clip) = display {
        let (top, bottom) = if replacement {
            (t::SPACE_LG + t::SPACE_XS, t::SPACE_XS)
        } else {
            (t::SPACE_XL, t::SPACE_SM)
        };
        let bounds = if pass.is_some() { body } else { rect };
        let mini = Rect::from_min_max(
            bounds.left_top() + vec2(t::SPACE_SM, top),
            rect.right_bottom() - vec2(t::SPACE_SM, bottom),
        );
        miniature(
            &ui,
            mini,
            &format!("{id}.miniature"),
            track,
            clip,
            cache,
            ink,
        );
    }
    if let (Some(a), Some(c)) = (active, current)
        && pass.is_none()
    {
        let progress = a.phase as f32 / c.len as f32;
        let line = rect.shrink(t::SPACE_XS);
        ui.painter().line_segment(
            [
                line.left_bottom(),
                pos2(line.left() + line.width() * progress, line.bottom()),
            ],
            Stroke::new(t::STROKE_WIDTH, ink),
        );
    }
    if future {
        return None;
    }
    if let Some(pass) = pass {
        recording_slot(&ui, body, &id, frame, track.id, pass);
    }
    if let Some(c) = current {
        r.dnd_set_drag_payload(DragPayload::Clip(c.id));
    }
    if egui::DragAndDrop::has_payload_of_type::<DragPayload>(ui.ctx())
        && let Some(payload) = r.dnd_release_payload::<DragPayload>()
        && let DragPayload::Clip(c) = *payload
        && track.clips.iter().any(|v| v.id == c)
    {
        assign(frame, scene, track, Some(c), None);
    }
    if let Some(cell) = cell {
        crate::ui::next::context::show(
            &r,
            frame.project,
            |_| Some(crate::ui::next::context::Target::Cell(cell)),
            |ui, target| assign_menu(ui, frame, scene, track, Some(target)),
        );
    } else {
        egui::Popup::menu(&r)
            .id(slot_menu(frame.view.epoch(), track.id, scene.id))
            .show(|ui| {
                // A single click both selects an empty slot and opens its assignment
                // menu. While that menu owns the keyboard the shell ignores shortcuts.
                use kit::shortcuts::{self, Action, Create};
                if selected && shortcuts::consume(ui.ctx(), Action::Create(Create::Clip)) {
                    frame.create_clip(track, create::Destination::Slot(scene.id), None);
                    ui.close();
                } else {
                    assign_menu(ui, frame, scene, track, None);
                }
            });
    }
    Some((r, cell))
}

fn assign(
    frame: &Frame,
    scene: &Scene,
    track: &Track,
    clip: Option<ClipId>,
    open: Option<&crate::ui::next::context::Open>,
) {
    frame.menu_edit(
        open,
        "Assign scene clip",
        Command::SetSceneClip {
            scene: scene.id,
            track: track.id,
            clip,
        },
    );
}
pub(super) fn lock(
    ui: &mut Ui,
    frame: &Frame,
    target: LockTarget,
    id: &str,
    open: Option<&crate::ui::next::context::Open>,
) {
    let locked = frame.project.is_locked(target);
    let label = if locked { "Unlock" } else { "Lock" };
    if named(ui.button(label), id).clicked() {
        frame.menu_edit(
            open,
            label,
            if locked {
                Command::Unlock { target }
            } else {
                Command::Lock { target }
            },
        );
        ui.close();
    }
}

fn assign_menu(
    ui: &mut Ui,
    frame: &Frame,
    scene: &Scene,
    track: &Track,
    open: Option<&crate::ui::next::context::Open>,
) {
    if named(
        ui.button("Add clip here"),
        &format!("scene.{}.track.{}.clip.add", scene.id.0, track.id.0),
    )
    .clicked()
    {
        frame.create_clip(track, create::Destination::Slot(scene.id), open);
        ui.close();
    }
    if let Some(&clip) = scene.clips.get(&track.id) {
        lock(
            ui,
            frame,
            LockTarget::Clip(clip),
            &format!("clip.{}.lock", clip.0),
            open,
        );
        if named(ui.button("Remove clip"), &format!("clip.{}.remove", clip.0)).clicked() {
            frame.menu_edit(open, "Remove clip", Command::RemoveClip { clip });
            ui.close();
        }
    }
    for (id, name) in std::iter::once((None, "Leave playing"))
        .chain(track.clips.iter().map(|c| (Some(c.id), c.name.as_str())))
    {
        let r = ui.selectable_label(scene.clips.get(&track.id) == id.as_ref(), name);
        let suffix = id.map_or_else(|| "clear".to_string(), |c| c.0.to_string());
        if named(
            r,
            &format!("scene.{}.track.{}.clip.{suffix}", scene.id.0, track.id.0),
        )
        .clicked()
        {
            assign(frame, scene, track, id, open);
            ui.close();
        }
    }
    if scene.clips.contains_key(&track.id)
        && named(
            ui.button("Stop track clip"),
            &format!("track.{}.stop-clip", track.id.0),
        )
        .clicked()
    {
        frame.launch_at("Stop clip", Command::StopClip { track: track.id }, open);
        ui.close();
    }
}

/// A proposed scene has no live controls until the conductor lands it.
pub(super) fn upcoming_scene(ui: &mut Ui, rect: Rect, scene: &Scene, when: &Landing, agent: bool) {
    let id = format!("scene.{}.preview", scene.id.0);
    let node = ui.interact(rect, ui.make_persistent_id(&id), Sense::hover());
    node.widget_info(|| WidgetInfo::labeled(Role::Label, true, &scene.name));
    node.ctx.accesskit_node_builder(node.id, |n| {
        n.set_label(&scene.name);
        n.set_value(format!("Up next · {when}"));
    });
    named(node, &id);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, t::RADIUS_MEDIUM, t::PANEL);
    p.text(
        rect.left_top() + vec2(t::SPACE_SM, t::SPACE_XS),
        Align2::LEFT_TOP,
        &scene.name,
        FontId::proportional(t::BODY),
        t::TEXT,
    );
    p.text(
        rect.left_bottom() + vec2(t::SPACE_SM, -t::SPACE_SM),
        Align2::LEFT_BOTTOM,
        format!("Up next · {}", when.remaining),
        FontId::proportional(t::CAPTION),
        if agent { t::AGENT_TEXT } else { t::TEXT_MUTED },
    );
}

/// Returns whether this row has a pending scene to outline across its tracks.
pub(super) fn scene_label(
    ui: &mut Ui,
    rect: Rect,
    scene: &Scene,
    frame: &Frame,
    rename: &mut Option<(SceneId, String)>,
    next: bool,
) -> bool {
    let slot = frame.slot;
    let current_scene = frame
        .sections
        .as_ref()
        .and_then(|s| s.current)
        .or_else(|| slot.map(|(i, _)| frame.project.song.slots[i].scene));
    let playing = frame.playing
        && current_scene.map_or_else(
            || {
                !scene.clips.is_empty()
                    && scene.clips.iter().all(|(track, clip)| {
                        frame
                            .view
                            .active_at(*track, frame.tick)
                            .is_some_and(|a| a.clip == *clip && a.launch <= frame.tick)
                    })
            },
            |id| id == scene.id,
        );
    let queued = frame.view.upcoming.as_ref().is_some_and(|u| {
        u.landing_bar > frame.tick
            && !scene.clips.is_empty()
            && scene.clips.iter().all(|(track, clip)| {
                u.performance
                    .active
                    .get(track)
                    .is_some_and(|a| a.clip == *clip && a.launch == u.landing_bar)
            })
    });
    ui.painter().rect_filled(rect, t::RADIUS_MEDIUM, t::PANEL);
    let play = Rect::from_min_max(
        rect.min,
        pos2(rect.left() + t::BUTTON_HEIGHT, rect.bottom()),
    );
    let response = action(
        ui,
        play,
        &format!("scene.{}.launch", scene.id.0),
        &format!("Launch {}", scene.name),
        playing,
    );
    let circle = Rect::from_center_size(play.center(), egui::Vec2::splat(t::SPACE_XL));
    ui.painter().circle_filled(
        circle.center(),
        circle.width() * 0.5,
        if playing { t::TEXT } else { t::CONTROL },
    );
    triangle(ui, circle, if playing { t::GROUND } else { t::TEXT }, true);
    if response.clicked() {
        frame.launch("Launch scene", Command::LaunchScene { scene: scene.id });
    }
    let mut body = rect;
    body.min.x = play.right();
    if let Some((id, name)) = rename
        && *id == scene.id
    {
        let mut edit = child(ui, ("rename", scene.id), body, body);
        let text = edit.add(
            egui::TextEdit::singleline(name)
                .id(Id::unique(("scenes.rename", scene.id)))
                .desired_width(body.width()),
        );
        named(text.clone(), &format!("scene.{}.name", scene.id.0));
        if named(
            edit.small_button("Save"),
            &format!("scene.{}.save", scene.id.0),
        )
        .clicked()
            || text.lost_focus() && edit.input(|i| i.key_pressed(egui::Key::Enter))
        {
            frame.handle.user(
                "Rename scene",
                Command::RenameScene {
                    scene: scene.id,
                    name: name.clone(),
                },
            );
            *rename = None;
        }
    } else {
        let r = action(
            ui,
            body,
            &format!("scene.{}.menu", scene.id.0),
            &scene.name,
            playing,
        );
        r.dnd_set_drag_payload(DragPayload::Scene(scene.id));
        let launch = scene
            .clips
            .iter()
            .filter_map(|(tid, id)| {
                let (track, clip) = frame
                    .project
                    .clip(*id)
                    .filter(|(track, _)| track.id == *tid)?;
                active_pass(
                    frame.view,
                    frame.project,
                    track,
                    clip,
                    frame.playing,
                    frame.tick,
                )
            })
            .min_by_key(|p| p.origin);
        let clock_meter = frame.view.bars(frame.tick as f64);
        let (elapsed, length, meter) = if let Some((i, first_bar)) =
            slot.filter(|&(i, _)| frame.project.song.slots[i].scene == scene.id)
        {
            let start = clock_meter.tick_of_bar(first_bar);
            let end =
                clock_meter.tick_of_bar(first_bar + u64::from(frame.project.song.slots[i].bars));
            (
                frame.tick - start,
                end - start,
                ClipMeter::new(clock_meter, start as i64),
            )
        } else {
            let start = launch.map_or(frame.tick as i64, |p| p.origin);
            let meter = if let Some(pass) = launch.filter(|_| playing) {
                pass.meter
            } else {
                scene_meter(frame.project, scene.id, slot, clock_meter)
                    .unwrap_or_else(|| ClipMeter::base(frame.project))
            };
            let length = frame
                .sections
                .as_ref()
                .filter(|s| s.current == Some(scene.id) && launch.is_some())
                .map(|s| {
                    clock_meter
                        .tick_of_bar(u64::from(s.switch_bar))
                        .saturating_sub_signed(start)
                })
                .filter(|len| *len > 0)
                .unwrap_or_else(|| {
                    scene
                        .clips
                        .iter()
                        .filter_map(|(tid, id)| {
                            frame
                                .project
                                .track(*tid)?
                                .clips
                                .iter()
                                .find(|c| c.id == *id)
                        })
                        .map(|c| u64::from(c.len))
                        .max()
                        .unwrap_or_else(|| meter.tick_of_bar(1))
                });
            (frame.tick.saturating_sub_signed(start), length, meter)
        };
        let bars = meter.bar_of(length - 1) + 1;
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(body));
        p.text(
            body.left_top() + vec2(t::SPACE_XS, t::SPACE_XS),
            Align2::LEFT_TOP,
            &scene.name,
            FontId::proportional(t::BODY),
            t::TEXT,
        );
        let proposal = if next {
            frame.section_at.as_ref().map(|at| ("Up next", at))
        } else if queued {
            frame.queued_at.as_ref().map(|at| ("Queued", at))
        } else {
            None
        };
        let caption = if let Some((kind, at)) = proposal {
            r.ctx
                .accesskit_node_builder(r.id, |n| n.set_value(format!("{kind} · {at}")));
            format!("{kind} · {}", at.remaining)
        } else {
            if playing {
                let position = meter.bar_of(elapsed % length) + 1;
                r.ctx.accesskit_node_builder(r.id, |n| {
                    n.set_value(format!("Playing · {position} / {bars}"))
                });
                format!("{position} / {bars}")
            } else {
                let caption = format!("{bars} bar{}", if bars == 1 { "" } else { "s" });
                r.ctx
                    .accesskit_node_builder(r.id, |n| n.set_value(caption.as_str()));
                caption
            }
        };
        p.text(
            body.left_bottom() + vec2(t::SPACE_XS, -t::SPACE_SM),
            Align2::LEFT_BOTTOM,
            caption,
            FontId::proportional(t::CAPTION),
            if next { t::AGENT_TEXT } else { t::TEXT_MUTED },
        );
        if playing {
            let frac = (elapsed % length) as f32 / length as f32;
            p.line_segment(
                [
                    body.left_bottom(),
                    pos2(body.left() + body.width() * frac, body.bottom()),
                ],
                Stroke::new(t::STROKE_WIDTH, t::TEXT),
            );
        }
        egui::Popup::menu(&r).show(|ui| {
            if named(ui.button("Rename"), &format!("scene.{}.rename", scene.id.0)).clicked() {
                *rename = Some((scene.id, scene.name.clone()));
                ui.memory_mut(|m| m.request_focus(Id::unique(("scenes.rename", scene.id))));
                ui.close();
            }
            if named(
                ui.button("Delete scene"),
                &format!("scene.{}.remove", scene.id.0),
            )
            .clicked()
            {
                frame
                    .handle
                    .user("Delete scene", Command::RemoveScene { scene: scene.id });
                ui.close();
            }
        });
    }
    next || queued
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conductor::Upcoming, model::Role};

    #[test]
    fn audible_and_queued_note_edits_share_their_warmed_miniatures_across_frames() {
        let commands = serde_json::json!([
            {"cmd": "add_track", "name": "Keys"},
            {"cmd": "add_clip", "track": 0, "name": "Pulse",
             "notes": [{"start": 0, "len": 240, "pitch": 60}]}
        ]);
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: "Create clip".into(),
            cmds: serde_json::from_value(commands).unwrap(),
        };
        let session = crate::command::apply_tx(Default::default(), &tx, 0)
            .unwrap()
            .session;
        let audible = &session.project.tracks[0].clips[0];
        let mut queued = audible.clone();
        let clip = Arc::make_mut(&mut queued);
        let mut note = clip.notes[0];
        note.id = clip.next_note;
        clip.next_note += 1;
        note.start = 480;
        Arc::make_mut(&mut clip.notes).push(note);

        let mut cache = Cache::default();
        for _ in 0..5 {
            assert_eq!(cache.miniature(&queued).len(), 2);
            assert_eq!(cache.miniature(audible).len(), 1);
            assert_eq!(cache.miniature_rebuilds, 2);
        }
        // Either snapshot may survive when the scheduled edit lands or is cancelled.
        for clip in [audible, &queued] {
            let mut settled = cache.clone();
            assert_eq!(settled.miniature(clip).len(), clip.notes.len());
            assert_eq!(settled.miniature_rebuilds, 2);
        }
    }

    #[test]
    fn upcoming_new_tracks_and_scenes_are_read_from_the_future_snapshot() {
        let track = TrackId(2);
        let id = ClipId(3);
        let scene = SceneId(4);
        let clip = Arc::new(Clip {
            allocation: Default::default(),
            id,
            name: "Arrival".into(),
            len: 3840,
            notes: Default::default(),
            next_note: 1,
            audio: None,
            comp: None,
            automation: vec![],
            midi: Default::default(),
        });
        let mut lane = Track::new(track, "Lead".into(), Role::Lead);
        lane.clips.push(clip.clone());
        let next = Project {
            tracks: vec![Arc::new(lane)],
            scenes: vec![Arc::new(Scene {
                id: scene,
                allocation: Default::default(),
                name: "Build".into(),
                clips: [(track, id)].into(),
            })],
            ..Default::default()
        };
        let mut view = View::default();
        view.upcoming = Some(Upcoming {
            project: next,
            performance: Default::default(),
            landing_bar: 3840,
            authors: vec![Author::Agent("Melody".into())],
        });
        let view = Arc::new(view);
        let mut cache = Cache::default();
        cache.refresh(&view, &view.session.project);
        assert_eq!(cache.future_columns[0].id, track);
        assert_eq!(cache.future_rows[0].id, scene);
        assert!(Arc::ptr_eq(
            cache.previews[&(scene, track)].as_ref().unwrap(),
            &clip
        ));
        assert_eq!(cache.authors, "Melody");
        assert!(view.session.project.tracks.is_empty());
    }
}
