//! Track lanes, placed clips and their drag handles.
use super::*;

pub(super) struct LaneFrame<'a> {
    pub project: &'a Project,
    pub view: &'a View,
    pub upcoming: Option<&'a Upcoming>,
    pub handle: &'a Handle,
    pub meter: Meter<'a>,
    pub grid: Snap<'a>,
    pub agent_preview: bool,
    pub origin: egui::Pos2,
}

impl LaneFrame<'_> {
    pub fn preview_color(&self, track: &Track) -> egui::Color32 {
        if self.agent_preview {
            AGENT
        } else {
            TRACKS[usize::from(track.color)].1
        }
    }
}

pub(super) struct LaneBand {
    track: TrackId,
    band: Band,
    // Rectangle in content coordinates and the items it covered on the last frame.
    reached: Option<(Rect, BandTargets)>,
}

#[derive(PartialEq)]
enum BandTargets {
    Time(Vec<TrackId>, u32, u32),
    Placements(Vec<(TrackId, Placement)>),
}

impl BandTargets {
    fn at(area: Rect, rows: &[(&Track, Rect)], axis: Axis, grid: Snap<'_>, extend: bool) -> Self {
        if !extend {
            let tracks = rows
                .iter()
                .filter(|(_, lane)| area.intersects(*lane))
                .map(|(track, _)| track.id)
                .collect();
            let start = geometry::snap(axis.at(area.left()), grid);
            let end = geometry::snap(axis.at(area.right()), grid);
            return Self::Time(tracks, start, end);
        }
        let mut hits = Vec::new();
        for &(track, lane) in rows {
            let blocks = lane.shrink2(egui::Vec2::Y * SPACE_XS);
            if area.intersects(blocks) {
                hits.extend(
                    track
                        .timeline
                        .iter()
                        .filter(|p| {
                            interval(axis, blocks, f64::from(p.start), f64::from(p.end()))
                                .is_some_and(|block| area.intersects(block))
                        })
                        .map(|&p| (track.id, p)),
                );
            }
        }
        Self::Placements(hits)
    }
}

impl Timeline {
    pub(super) fn lane(
        &mut self,
        ui: &mut Ui,
        axis: Axis,
        track: &Track,
        frame: &LaneFrame<'_>,
        selection: &mut EditSelection,
    ) -> bool {
        let mut open_detail = false;
        let lane = axis.rect;
        let LaneFrame {
            view,
            handle,
            meter,
            grid,
            ..
        } = *frame;
        let painter = ui.painter_at(lane);
        for (_, x) in time_axis::bar_lines(axis, super::super::clip_meter::ClipMeter::new(meter, 0))
        {
            painter.vline(x, lane.y_range(), Stroke::new(HAIRLINE, LINE));
        }
        let lane_response = ui.interact(
            lane,
            ui.scope_id().with(("timeline.lane", track.id)),
            Sense::click_and_drag(),
        );
        named(
            &lane_response,
            &format!("timeline.track.{}.lane", track.id.0),
            &format!("{} placements", track.name),
        );
        use crate::ui::next::context::{self, Target};
        context::show(
            &lane_response,
            frame.project,
            |pos| {
                Some(Target::Time(
                    track.id,
                    axis.at(pos.x) as u32,
                    geometry::snap(axis.at(pos.x), grid),
                ))
            },
            |ui, open| open.placements(ui, handle, self),
        );
        if let Some(band) = Band::start(&lane_response, frame.origin) {
            self.band = Some(LaneBand {
                track: track.id,
                band,
                reached: None,
            });
        }
        let create = super::super::selection::create::double_click(
            &lane_response,
            view.epoch(),
            frame.project,
            Some(axis),
        );
        if lane_response.clicked()
            && let Some(pos) = lane_response.interact_pointer_pos()
        {
            self.cursor = axis.containing_bar(pos.x, meter);
            selection.timeline_cursor(track.id, u64::from(self.cursor));
            if let Some(pos) = create
                && self.arrangement.is_none()
            {
                self.create_clip(
                    frame,
                    selection,
                    track.id,
                    axis.containing_bar(pos.x, meter),
                );
            }
            open_detail = true;
        }
        if egui::DragAndDrop::has_payload_of_type::<DragPayload>(ui.ctx())
            && let Some(payload) = lane_response.dnd_release_payload::<DragPayload>()
            && let DragPayload::Clip(id) = *payload
            && let Some(clip) = track.clips.iter().find(|c| c.id == id)
            && let Some(pos) = ui.ctx().pointer_latest_pos()
        {
            let start = geometry::snap(axis.at(pos.x), grid);
            self.command(
                handle,
                "Place clip",
                vec![Command::PlaceClip {
                    clip: id,
                    start,
                    len: clip.len,
                    offset: None,
                }],
            );
            selection.placement(
                track.id,
                Placement {
                    clip: id,
                    start,
                    len: clip.len,
                    offset: 0,
                },
                false,
            );
            self.follow_placement(selection);
            open_detail = true;
        }
        let future = frame.upcoming.and_then(|u| u.project.track(track.id));
        for &p in &track.timeline {
            let Some(rect) = interval(axis, lane, f64::from(p.start), f64::from(p.end())) else {
                continue;
            };
            let Some(clip) = track.clips.iter().find(|c| c.id == p.clip) else {
                continue;
            };
            let rect = rect.shrink2(egui::Vec2::Y * SPACE_XS);
            let id = format!("timeline.placement.{}.{}", track.id.0, p.start);
            // egui remembers this ID from pointer-down, before a move crosses the drag threshold.
            let widget =
                ui.scope_id()
                    .with((&id, view.epoch(), Arc::as_ptr(clip), p.len, p.offset));
            let body = ui.interact(rect, widget, Sense::click_and_drag());
            body.widget_info(|| {
                WidgetInfo::selected(
                    Role::Button,
                    body.enabled(),
                    selection.has_placement(track.id, p),
                    &clip.name,
                )
            });
            probe::identify(&body, &id);
            context::show(
                &body,
                frame.project,
                |pos| {
                    let tick = axis.at(pos.x);
                    Some(Target::Placement(
                        track.id,
                        p,
                        tick as u32,
                        geometry::snap(tick, grid),
                    ))
                },
                |ui, open| open.placements(ui, handle, self),
            );
            let end = axis.x(f64::from(p.end()));
            let visible = rect.intersect(ui.clip_rect());
            let resize = resize_grip(visible, end).map(|grip| {
                let resize = ui
                    .interact(grip, body.id.with("resize"), Sense::drag())
                    .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                named(&resize, &format!("{id}.resize"), "Resize placement");
                resize
            });
            let gesture = resize
                .as_ref()
                .filter(|r| r.is_pointer_button_down_on() || r.dragged() || r.drag_stopped())
                .unwrap_or(&body);
            if body.clicked() || gesture.drag_started() {
                let extend = body.clicked() && ui.input(|i| i.modifiers.shift);
                selection.placement(track.id, p, extend);
                self.follow_placement(selection);
                open_detail = !extend;
            }
            if ui.input(|i| i.pointer.primary_pressed())
                && gesture.is_pointer_button_down_on()
                && let Some(origin) = ui.input(|i| i.pointer.press_origin())
            {
                self.drag = Some(Drag {
                    widget: gesture.id,
                    clip: Arc::clone(clip),
                    track: track.id,
                    original: p,
                    edit: if gesture.id == body.id {
                        Edit::Move
                    } else {
                        Edit::Resize
                    },
                    origin: origin.x,
                });
            }
            let candidate = self
                .drag
                .as_ref()
                .filter(|d| d.widget == gesture.id && (gesture.dragged() || gesture.drag_stopped()))
                .and_then(|d| {
                    let pointer = ui.ctx().pointer_latest_pos()?;
                    lane.intersect(ui.clip_rect())
                        .contains(pointer)
                        .then(|| d.edit.apply(p, axis.delta(pointer.x - d.origin), grid))
                });
            let showing = candidate.unwrap_or(p);
            if let Some(drawn) = interval(
                axis,
                lane,
                f64::from(showing.start),
                f64::from(showing.end()),
            ) {
                let r = drawn.shrink2(egui::Vec2::Y * SPACE_XS);
                clip_block(
                    &painter,
                    axis,
                    r,
                    showing,
                    clip,
                    TRACKS[usize::from(track.color)].1,
                );
                if let Some(recording) = &clip.audio {
                    let ink = TRACKS[usize::from(track.color)].1;
                    let block =
                        audio::Block::new(axis, r, showing, frame.project, clip.len, recording);
                    if recording.media.pcm().is_none() {
                        let locate = block.locate(ui, &body, &id);
                        if kit::clicked_on(
                            &locate,
                            (super::super::audio::Target::new(view.epoch(), clip), p),
                        ) {
                            self.locate = Some(clip.clone());
                        }
                    } else if selection.has_placement(track.id, p) && candidate.is_none() {
                        block.edit(ui, frame, clip, track.id, ink, self);
                    } else {
                        block.paint(&painter, recording, ink);
                    }
                }
                if selection.has_placement(track.id, p)
                    || body.has_focus()
                    || resize.as_ref().is_some_and(Response::has_focus)
                {
                    painter.rect_stroke(
                        r,
                        RADIUS_MEDIUM,
                        Stroke::new(STROKE_WIDTH, TEXT),
                        StrokeKind::Inside,
                    );
                }
                if frame.upcoming.is_some() && future.is_none_or(|t| !t.timeline.contains(&p)) {
                    painter.rect_stroke(
                        r,
                        RADIUS_MEDIUM,
                        Stroke::new(STROKE_WIDTH, frame.preview_color(track)),
                        StrokeKind::Inside,
                    );
                }
            }
            if gesture.drag_stopped() {
                self.drag = None;
                if let Some(moved) = candidate.filter(|m| *m != p) {
                    if view
                        .session
                        .project
                        .track(track.id)
                        .is_some_and(|t| t.timeline.contains(&p))
                    {
                        self.edit(handle, view.epoch(), track.id, clip, p, moved);
                    } else {
                        self.message = "This placement changed during the drag.".into();
                    }
                }
            }
        }
        if let Items::Time { tracks, start, end } = &selection.items
            && tracks.contains(&track.id)
            && let Some(area) = interval(axis, lane, *start as f64, *end as f64)
        {
            Band::paint(ui, area);
            marker(
                ui,
                &format!("timeline.track.{}.range", track.id.0),
                &format!("Ticks {start} to {end}"),
                area,
            );
        }
        open_detail
    }

    pub(super) fn finish_band(
        &mut self,
        ui: &Ui,
        axis: Axis,
        rows: &[(&Track, Rect)],
        frame: &LaneFrame<'_>,
        selection: &mut EditSelection,
    ) {
        let Some(mut drag) = self.band.take() else {
            return;
        };
        // A queued preview can move the pressed lane out from under the anchor.
        let band = drag.band;
        let anchor = band.anchor(frame.origin);
        let anchored = rows
            .iter()
            .any(|(track, lane)| track.id == drag.track && lane.contains(anchor));
        let clip = rows
            .iter()
            .fold(Rect::NOTHING, |bounds, (_, lane)| bounds.union(*lane))
            .intersect(ui.clip_rect());
        let Some((area, released)) = (anchored && clip.is_positive())
            .then(|| band.bounds(ui, frame.origin, clip))
            .flatten()
        else {
            return;
        };
        let targets_at = |area| BandTargets::at(area, rows, axis, frame.grid, band.extend);
        let origin = frame.origin.to_vec2();
        // Recheck the rectangle already traced before accepting more motion or a release.
        // A preview can move rows at the far end even when the press stays on its track.
        let targets = match drag.reached.take() {
            Some((prior, expected)) => {
                let prior = prior.translate(origin);
                if targets_at(prior) != expected {
                    return;
                }
                if prior == area {
                    expected
                } else {
                    targets_at(area)
                }
            }
            None => targets_at(area),
        };
        Band::paint(ui, area);
        if !released {
            drag.reached = Some((area.translate(-origin), targets));
            self.band = Some(drag);
            return;
        }
        match targets {
            BandTargets::Placements(hits) => {
                selection.placements(hits, true);
                self.follow_placement(selection);
            }
            BandTargets::Time(tracks, start, end) => {
                self.cursor = start;
                selection.time(tracks, u64::from(start), u64::from(end));
            }
        }
    }
}

pub(super) fn summary(ui: &Ui, axis: Axis, group: &Track, members: &[Arc<Track>]) {
    if !ui.is_rect_visible(axis.rect) {
        return;
    }
    let paint = ui.painter_at(axis.rect);
    paint.rect_filled(
        axis.rect,
        RADIUS_SMALL,
        TRACKS[usize::from(group.color)].1.gamma_multiply(0.08),
    );
    let leaves = members.iter().filter(|t| !t.is_group());
    let count = leaves.clone().count();
    if count == 0 {
        return;
    }
    let pitch = ((axis.rect.height() - SPACE_SM) / count as f32).min(SPACE_MD);
    let mut y = axis.rect.center().y - pitch * count as f32 / 2.;
    for member in leaves {
        let row = Rect::from_min_size(
            pos2(axis.rect.left(), y),
            vec2(axis.rect.width(), (pitch - HAIRLINE).max(HAIRLINE)),
        );
        let ink = TRACKS[usize::from(member.color)].1;
        for p in &member.timeline {
            if let Some(rect) = interval(axis, row, f64::from(p.start), f64::from(p.end())) {
                paint.rect_filled(rect.shrink2(egui::Vec2::X * HAIRLINE), RADIUS_MARKER, ink);
            }
        }
        y += pitch;
    }
}

pub(super) fn track_header(
    timeline: &mut Timeline,
    ui: &mut Ui,
    track: &Arc<Track>,
    selected: bool,
    button: &Response,
    frame: &LaneFrame<'_>,
    source: Option<&takes::Source>,
    groups: &mut super::super::groups::Groups,
    order: &super::super::groups::Rows<'_>,
) {
    let rect = button
        .rect
        .with_max_x(button.rect.right() + BUTTON_HEIGHT + SPACE_SM);
    let card = rect
        .with_max_y(rect.bottom() + BUTTON_HEIGHT + SPACE_XS)
        .shrink2(vec2(SPACE_XS, HAIRLINE));
    let paint = ui.painter_at(card);
    let fill = if selected || button.hovered() {
        CONTROL
    } else {
        RAISED
    };
    paint.rect_filled(card, RADIUS_SMALL, fill);
    if button.has_focus() {
        paint.rect_stroke(
            card,
            RADIUS_SMALL,
            Stroke::new(STROKE_WIDTH, TEXT),
            StrokeKind::Inside,
        );
    }
    let top = card.top() + SPACE_SM;
    let left = card.left() + SPACE_SM;
    let depth = order.tree[&track.id]
        .depth
        .min(((card.center().x - left) / SPACE_SM) as usize);
    let mut margin = left + depth as f32 * SPACE_SM;
    let mut parent = track.parent;
    for level in (0..depth).rev() {
        let Some(id) = parent else { break };
        let ancestor = &frame.project.tracks[order.tree[&id].range.start];
        paint.vline(
            left + level as f32 * SPACE_SM,
            card.y_range(),
            Stroke::new(STROKE_WIDTH, TRACKS[usize::from(ancestor.color)].1),
        );
        parent = ancestor.parent;
    }
    if track.is_group() {
        let fold = rect.with_min_x(margin).with_max_x(margin + SPACE_LG);
        groups.chevron(ui, track, fold, &format!("timeline.track.{}", track.id.0));
        margin = fold.right() + SPACE_XS;
    }
    let swatch = Rect::from_min_size(pos2(margin, top + HAIRLINE), egui::Vec2::splat(SPACE_MD));
    paint.rect_filled(swatch, RADIUS_MARKER, TRACKS[usize::from(track.color)].1);
    let name = Rect::from_min_max(
        pos2(swatch.right() + SPACE_XS, top),
        pos2(button.rect.right(), rect.center().y + SPACE_XS),
    );
    label(&paint, name, &track.name, TEXT);
    let clips = track.clips.len();
    let caption = match source {
        _ if track.frozen.is_some() => "Frozen".to_owned(),
        None if track.is_group() => order.summary(track),
        Some(source) => source.caption(),
        None if frame
            .view
            .session
            .perf
            .timeline_pass
            .as_ref()
            .is_some_and(|p| p.tracks.contains_key(&track.id)) =>
        {
            "Recording".into()
        }
        None => track
            .owner
            .clone()
            .unwrap_or_else(|| format!("{clips} clip{}", if clips == 1 { "" } else { "s" })),
    };
    button.widget_info(|| {
        WidgetInfo::selected(Role::Button, button.enabled(), selected, &track.name)
    });
    button.ctx.accesskit_node_builder(button.id, |node| {
        node.set_value(caption.clone());
    });
    let detail = Rect::from_min_max(name.left_bottom(), pos2(name.right(), rect.bottom()));
    let base = format!("timeline.track.{}", track.id.0);
    if track.frozen.is_some() {
        super::super::freeze::snowflake(
            ui,
            detail.with_max_x(detail.left() + SPACE_XL),
            frame.view,
            track,
            &base,
        );
        label(
            &paint,
            detail.with_min_x(detail.left() + SPACE_XL),
            "Frozen",
            TEXT_MUTED,
        );
    } else if track.is_audio() {
        super::super::inputs::button(ui, detail, &base, frame.handle, frame.view, track);
    } else {
        paint
            .with_clip_rect(paint.clip_rect().intersect(detail))
            .text(
                detail.left_center() + egui::Vec2::X * SPACE_XS,
                Align2::LEFT_CENTER,
                caption,
                FontId::proportional(CAPTION),
                TEXT_MUTED,
            );
    }
    let toggle = Rect::from_min_size(
        pos2(
            card.right() - BUTTON_HEIGHT - SPACE_XS,
            rect.center().y - BUTTON_HEIGHT / 2.,
        ),
        egui::Vec2::splat(BUTTON_HEIGHT),
    );
    timeline
        .automation
        .track_button(ui, toggle, track, frame.view.epoch());
    let buttons = card
        .with_min_y(rect.bottom())
        .shrink2(egui::Vec2::X * SPACE_XS);
    let controls = super::super::scenes::TrackControls {
        track,
        view: frame.view,
        handle: frame.handle,
    };
    let locked = frame
        .project
        .is_locked(crate::model::LockTarget::Track(track.id));
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(&base)
            .max_rect(buttons)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.spacing_mut().item_spacing.x = SPACE_XS;
    let slots = if source.is_some() { 5. } else { 4. };
    if buttons.width() >= slots * BUTTON_HEIGHT + (slots - 1.) * SPACE_XS {
        controls.switches(&mut row, &base, Some(locked));
    } else {
        let more = kit::icon_action(
            &mut row,
            &format!("{base}.more"),
            "Track controls",
            kit::icon::Icon::More,
        );
        egui::Popup::menu(&more).show(|ui| {
            ui.horizontal(|ui| controls.switches(ui, &base, Some(locked)));
        });
    }
    if let Some(source) = source {
        timeline.flatten_button(&mut row, frame, source);
    }
}

fn resize_grip(visible: Rect, end: f32) -> Option<Rect> {
    if !visible.is_positive() || !visible.x_range().contains(end) {
        return None;
    }
    let mut grip = visible;
    grip.min.x = end - SPACE_MD.min(visible.width() / 3.0);
    Some(grip)
}

pub(super) fn preview(
    ui: &mut Ui,
    axis: Axis,
    labels: f32,
    future: &Track,
    audible: Option<&Track>,
    color: egui::Color32,
    project: &Project,
) {
    let mut changes = future
        .timeline
        .iter()
        .filter_map(|&p| {
            let clip = future.clips.iter().find(|c| c.id == p.clip)?;
            let unchanged = audible
                .is_some_and(|t| t.timeline.contains(&p) && t.clips.iter().any(|c| c == clip));
            (!unchanged).then_some((p, clip))
        })
        .peekable();
    if audible.is_some() && changes.peek().is_none() {
        return;
    }
    let caption = if audible.is_some() {
        "Queued"
    } else {
        &future.name
    };
    let (_, lane) = row(ui, labels, caption, TIMELINE_TRACK_HEIGHT);
    let axis = Axis { rect: lane, ..axis };
    let painter = ui.painter_at(lane);
    for (p, clip) in changes {
        if let Some(visible) = interval(axis, axis.rect, f64::from(p.start), f64::from(p.end())) {
            let r = visible.shrink2(egui::Vec2::Y * SPACE_XS);
            clip_block(
                &painter,
                axis,
                r,
                p,
                clip,
                TRACKS[usize::from(future.color)].1,
            );
            if let Some(recording) = &clip.audio {
                audio::Block::new(axis, r, p, project, clip.len, recording).paint(
                    &painter,
                    recording,
                    TRACKS[usize::from(future.color)].1,
                );
            }
            marker(
                ui,
                &format!("timeline.preview.{}.{}", future.id.0, p.start),
                &format!("Queued {}", clip.name),
                r,
            );
            painter.rect_stroke(
                r,
                RADIUS_MEDIUM,
                Stroke::new(STROKE_WIDTH, color),
                StrokeKind::Inside,
            );
        }
    }
}

fn clip_block(
    painter: &Painter,
    axis: Axis,
    r: Rect,
    placement: Placement,
    clip: &Clip,
    color: egui::Color32,
) {
    painter.add(CONTROL_SHADOW.as_shape(r, RADIUS_MEDIUM));
    let paint = painter.with_clip_rect(painter.clip_rect().intersect(r));
    paint.rect_filled(r, RADIUS_MEDIUM, RAISED.lerp_to_gamma(color, 0.24));
    paint.rect_stroke(
        r,
        RADIUS_MEDIUM,
        Stroke::new(HAIRLINE, RAISED.lerp_to_gamma(color, 0.54)),
        StrokeKind::Inside,
    );
    let mut name_rect = r.shrink2(egui::Vec2::X * SPACE_XS);
    name_rect.max.y = if clip.comp.is_some() || clip.audio.is_some() {
        r.top() + SPACE_XL
    } else {
        name_rect.center().y
    };
    if let Some(env) = clip.automation.first() {
        let badge = name_rect.with_min_x(name_rect.right() - SPACE_XL);
        name_rect.max.x = badge.left();
        paint.text(
            badge.center(),
            Align2::CENTER_CENTER,
            "Env",
            FontId::proportional(CAPTION),
            color,
        );
        super::automation::envelope(&paint, axis, r, placement, clip.len, env);
    }
    label(&paint, name_rect, &clip.name, TEXT);
    if clip.comp.is_some() {
        let body = r.with_min_y(name_rect.bottom());
        takes::paint(&paint, axis, body, placement, clip, color, None);
        return;
    }
    if clip.audio.is_some() || clip.notes.is_empty() || clip.len == 0 {
        return;
    }
    let inset = r.shrink2(vec2(SPACE_XS, SPACE_XS));
    if !inset.is_positive() {
        return;
    }
    let notes = paint.with_clip_rect(paint.clip_rect().intersect(inset));
    let first = f64::from(placement.start);
    let loop_ticks = f64::from(clip.len);
    if axis.x(first + loop_ticks) - axis.x(first) < STROKE_WIDTH {
        // At this zoom individual repeats fall inside a single pixel.
        notes.hline(
            inset.x_range(),
            inset.bottom() - SPACE_XS,
            Stroke::new(STROKE_WIDTH, color),
        );
        return;
    }
    let lowest = clip.notes.iter().map(|n| n.pitch).min().unwrap_or(0);
    let highest = clip.notes.iter().map(|n| n.pitch).max().unwrap_or(lowest);
    for (from, to, pitch) in shown(placement, clip, axis.at(r.left()), axis.at(r.right())) {
        let y = egui::lerp(
            inset.bottom()..=inset.center().y,
            f32::from(pitch - lowest) / f32::from((highest - lowest).max(1)),
        );
        notes.hline(
            axis.x(from)..=axis.x(to),
            y,
            Stroke::new(STROKE_WIDTH, color),
        );
    }
}

/// Visible loop origins, including the partly trimmed first pass.
pub(super) fn loops(
    placement: Placement,
    len: u32,
    from: f64,
    to: f64,
) -> impl Iterator<Item = f64> {
    let first = f64::from(placement.start) - f64::from(placement.offset);
    let ticks = f64::from(len.max(1));
    let first_loop = ((from - first) / ticks).floor().max(0.0) as u64;
    let end = to.min(f64::from(placement.end()));
    (first_loop..)
        .map(move |pass| first + pass as f64 * ticks)
        .take_while(move |origin| *origin < end)
}

/// Visible note starts, ends and pitches in song ticks.
fn shown(
    placement: Placement,
    clip: &Clip,
    from: f64,
    to: f64,
) -> impl Iterator<Item = (f64, f64, u8)> + '_ {
    let start = f64::from(placement.start);
    let end = to.min(f64::from(placement.end()));
    loops(placement, clip.len, from, to).flat_map(move |origin| {
        clip.notes
            .iter()
            .map(move |n| (origin + f64::from(n.start), n))
            .take_while(move |(at, _)| *at < end)
            .filter(move |(at, _)| *at >= start)
            .map(|(at, n)| (at, at + f64::from(n.len), n.pitch))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placement_shows_its_clip_from_its_offset() {
        use crate::model::{ClipId, Note};
        let note = |id, start, pitch| Note {
            id,
            start,
            len: 240,
            pitch,
            vel: 100,
            prob: 1.0,
            ratchet: 1,
            cond: Default::default(),
        };
        let clip = Clip {
            allocation: Default::default(),
            id: ClipId(1),
            name: "Loop".into(),
            len: 3840,
            notes: std::sync::Arc::new(vec![note(1, 0, 40), note(2, 1920, 50)]),
            next_note: 3,
            audio: None,
            comp: None,
            automation: Vec::new(),
            midi: Default::default(),
        };
        // The second half of a placement split at 1920: its own notes only.
        let second = Placement {
            clip: ClipId(1),
            start: 1920,
            len: 5760,
            offset: 1920,
        };
        let all: Vec<_> = shown(second, &clip, 0.0, 10_000.0).collect();
        assert_eq!(
            all,
            [
                (1920.0, 2160.0, 50),
                (3840.0, 4080.0, 40),
                (5760.0, 6000.0, 50)
            ]
        );
        // Passes wholly left of the view are skipped.
        let visible: Vec<_> = shown(second, &clip, 4000.0, 6000.0).collect();
        assert_eq!(visible, [(3840.0, 4080.0, 40), (5760.0, 6000.0, 50)]);
    }

    #[test]
    fn only_a_visible_placement_end_has_a_resize_grip() {
        let viewport = Rect::from_min_max(pos2(40.0, 0.0), pos2(140.0, 30.0));
        let axis = Axis {
            first: 100.0,
            span: 200.0,
            rect: viewport,
        };
        // Both long blocks cover the entire viewport. Only one ends at its edge.
        for (end, visible_end) in [(240.0, true), (300.0, true), (310.0, false)] {
            let block = interval(axis, viewport, 0.0, end).unwrap();
            let grip = resize_grip(block, axis.x(end));
            assert_eq!(grip.map(|r| r.right()), visible_end.then(|| axis.x(end)));
        }
    }
}
