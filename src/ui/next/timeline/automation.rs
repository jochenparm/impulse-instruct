//! Timeline lanes keep their own time axis even when clips move.
use super::*;
use crate::{
    engine::params::Parameters,
    model::{AutomationMode, InsertId, LanePoint, LaneTarget, TimelineLane},
};
use egui::{Color32, PointerButton, Pos2};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Lanes {
    open: BTreeMap<TrackId, Arc<()>>,
    filter: String,
}

impl Lanes {
    fn visible(&self, t: &Track) -> bool {
        self.open
            .get(&t.id)
            .is_some_and(|id| Arc::ptr_eq(id, &t.allocation))
    }

    pub(super) fn any(&self, project: &Project) -> bool {
        project.tracks.iter().any(|t| self.visible(t))
    }

    pub(super) fn track_button(&mut self, ui: &mut Ui, rect: Rect, track: &Arc<Track>, epoch: u64) {
        let open = self.visible(track);
        let id = format!("timeline.track.{}.automation", track.id.0);
        let mut area = ui.new_child(egui::UiBuilder::new().id_salt(&id).max_rect(rect));
        let button = kit::icon_button(
            &mut area,
            &id,
            "Show or hide automation",
            kit::icon::Icon::Automation,
            open,
        );
        if kit::clicked_on(&button, (Owner(epoch, track.clone()), open)) {
            if open {
                self.open.remove(&track.id);
            } else {
                self.open.insert(track.id, track.allocation.clone());
            }
        }
    }
}

#[derive(Clone)]
struct Owner(u64, Arc<Track>);

impl PartialEq for Owner {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && Arc::ptr_eq(&self.1, &other.1)
    }
}

enum Edit {
    Add(LaneTarget, f64),
    Points(Vec<LanePoint>),
    Mode(AutomationMode),
    Enabled(bool),
}

impl Edit {
    fn command(self, track: TrackId, target: LaneTarget) -> Command {
        let mut enabled = None;
        let mut mode = None;
        let mut points = None;
        let mut target = target;
        match self {
            Self::Enabled(on) => enabled = Some(on),
            Self::Mode(m) => mode = Some(m),
            Self::Points(line) => points = Some(line),
            Self::Add(t, value) => {
                target = t;
                points = Some(vec![LanePoint {
                    tick: 0,
                    value,
                    curve: 0.,
                }]);
            }
        }
        Command::SetTimelineAutomation {
            track,
            target,
            enabled,
            mode,
            points,
        }
    }
}

impl Timeline {
    pub(in crate::ui::next) fn toggle_automation(&mut self, project: &Project) {
        let show = !self.automation.any(project);
        self.automation.open.clear();
        if show {
            self.automation
                .open
                .extend(project.tracks.iter().map(|t| (t.id, t.allocation.clone())));
        }
    }

    pub(super) fn automation_rows(
        &mut self,
        ui: &mut Ui,
        frame: &LaneFrame<'_>,
        axis: Axis,
        labels: f32,
        track: &Arc<Track>,
        playhead: Option<u64>,
    ) {
        if !self.automation.visible(track) {
            return;
        }
        let owner = Owner(frame.view.epoch(), track.clone());
        let banks = banks(frame.handle, track);
        let prefix = format!("timeline.track.{}.lane", track.id.0);
        let width = labels - SPACE_SM * 2.;
        if track.automation_lanes.is_empty() {
            let (head, lane) = row(ui, labels, "", BUTTON_HEIGHT + SPACE_SM);
            let mut controls = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(&prefix)
                    .max_rect(head.shrink2(vec2(SPACE_SM, SPACE_XS))),
            );
            label(
                ui.painter(),
                lane,
                "Choose a parameter to add a lane",
                TEXT_MUTED,
            );
            if let Some(edit) = choose(
                &mut controls,
                &prefix,
                "Add automation",
                frame.project,
                &owner,
                &banks,
                &mut self.automation.filter,
            ) {
                self.write_lane(frame, owner, edit, LaneTarget::Volume);
            }
            return;
        }

        for line in &track.automation_lanes {
            let (head, rect) = row(ui, labels, "", TIMELINE_TRACK_HEIGHT);
            if !ui.is_rect_visible(head.union(rect)) {
                continue;
            }
            let meta = Parameter::new(line, frame.project, &banks);
            let base = format!("{prefix}.{}", target_id(line.target));
            let mut controls = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(&base)
                    .max_rect(head.shrink2(vec2(SPACE_SM, SPACE_XS))),
            );
            let mut action = choose(
                &mut controls,
                &base,
                &meta.name,
                frame.project,
                &owner,
                &banks,
                &mut self.automation.filter,
            );
            controls.horizontal(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.x = SPACE_XS;
                ui.spacing_mut().button_padding.x = SPACE_XS;
                let id = format!("{base}.mode");
                let menu = ui.menu_button(mode_name(line.mode), |ui| {
                    for mode in [
                        AutomationMode::Read,
                        AutomationMode::Write,
                        AutomationMode::Latch,
                        AutomationMode::Touch,
                    ] {
                        let name = mode_name(mode);
                        let button =
                            kit::pill(ui, &format!("{id}.{name}"), name, mode == line.mode);
                        if kit::clicked_on(&button, (owner.clone(), line.target, mode)) {
                            action = Some(Edit::Mode(mode));
                            ui.close();
                        }
                    }
                });
                probe::identify(&menu.response, &id);
                let on = kit::pill(
                    ui,
                    &format!("{base}.enabled"),
                    if line.enabled { "On" } else { "Off" },
                    line.enabled,
                );
                if kit::clicked_on(&on, (owner.clone(), line.target)) {
                    action = Some(Edit::Enabled(!line.enabled));
                }
                let remove = kit::icon_action(
                    ui,
                    &format!("{base}.remove"),
                    "Remove automation lane",
                    kit::icon::Icon::Delete,
                );
                if kit::clicked_on(&remove, (owner.clone(), line.target)) {
                    action = Some(Edit::Points(vec![]));
                }
            });
            let graph = Graph {
                axis: Axis { rect, ..axis },
                range: meta.range,
            };
            let edit = graph.edit(ui, &base, frame, &owner, line, playhead);
            if let Some(action) = edit.or(action) {
                self.write_lane(frame, owner.clone(), action, line.target);
            }
        }
    }

    fn write_lane(&mut self, frame: &LaneFrame<'_>, owner: Owner, edit: Edit, target: LaneTarget) {
        let track = owner.1.id;
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: "Edit Timeline automation".into(),
            cmds: vec![edit.command(track, target)],
        };
        self.message.clear();
        self.changes.push(frame.handle.submit_checked(
            owner.0,
            tx,
            "The track changed. Try again.",
            move |project| {
                project
                    .track(track)
                    .is_some_and(|t| Arc::ptr_eq(t, &owner.1))
            },
        ));
    }
}

fn target_id(t: LaneTarget) -> String {
    match t {
        LaneTarget::Volume => "volume".into(),
        LaneTarget::Pan => "pan".into(),
        LaneTarget::Send { bus } => format!("send.{}", bus.0),
        LaneTarget::Parameter { insert, id } => match insert {
            Some(i) => format!("insert.{}.{}", i.0, id),
            None => format!("instrument.{id}"),
        },
    }
}

pub(in crate::ui::next) fn mode_name(mode: AutomationMode) -> &'static str {
    match mode {
        AutomationMode::Read => "Read",
        AutomationMode::Write => "Write",
        AutomationMode::Latch => "Latch",
        AutomationMode::Touch => "Touch",
    }
}

type Bank = (Option<InsertId>, Arc<Parameters>);

fn banks(handle: &Handle, track: &Track) -> Vec<Bank> {
    let shared = handle.shared();
    let instrument = track
        .instrument
        .as_ref()
        .and_then(|i| shared.controls(track.id, &i.plugin))
        .map(|b| (None, b));
    let inserts = track
        .inserts
        .iter()
        .filter_map(|i| shared.insert_controls_for(i).map(|b| (Some(i.id), b)));
    instrument.into_iter().chain(inserts).collect()
}

struct Parameter {
    name: String,
    range: (f64, f64),
}

impl Parameter {
    fn new(line: &TimelineLane, project: &Project, banks: &[Bank]) -> Self {
        let (name, range) = match line.target {
            LaneTarget::Volume => ("Volume".into(), (0., 2.)),
            LaneTarget::Pan => ("Pan".into(), (-1., 1.)),
            LaneTarget::Send { bus } => (
                format!(
                    "Send · {}",
                    project.bus(bus).map_or("Return", |b| b.name.as_str())
                ),
                (0., 2.),
            ),
            LaneTarget::Parameter { insert, id } => {
                let info = banks
                    .iter()
                    .find(|(i, _)| *i == insert)
                    .and_then(|(_, b)| b.get(id));
                match info {
                    Some(p) if p.max > p.min => (p.name.clone(), (p.min, p.max)),
                    _ => (
                        format!("Parameter {id}"),
                        line.points.iter().fold((0.0_f64, 1.0_f64), |(lo, hi), p| {
                            (lo.min(p.value), hi.max(p.value))
                        }),
                    ),
                }
            }
        };
        Self { name, range }
    }
}

fn choose(
    ui: &mut Ui,
    base: &str,
    name: &str,
    project: &Project,
    owner: &Owner,
    banks: &[Bank],
    filter: &mut String,
) -> Option<Edit> {
    let mut add = None;
    let id = format!("{base}.target");
    let track = &owner.1;
    let menu = egui::ComboBox::from_id_salt(&id)
        .width(ui.available_width())
        .truncate()
        .selected_text(name)
        .show_ui(ui, |ui| {
            if !banks.is_empty() {
                let field =
                    ui.add(egui::TextEdit::singleline(filter).hint_text("Find a parameter"));
                probe::identify(&field, &format!("{id}.search"));
            } else {
                filter.clear();
            }
            let needle = filter.to_lowercase();
            let mut item = |target: LaneTarget, label: &str, value: f64| {
                if !needle.is_empty() && !label.to_lowercase().contains(&needle) {
                    return;
                }
                let exists = track.automation_lanes.iter().any(|l| l.target == target);
                let button = ui.add_enabled(!exists, egui::Button::selectable(exists, label));
                probe::identify(&button, &format!("{id}.{}", target_id(target)));
                if kit::clicked_on(&button, (owner.clone(), target)) {
                    add = Some(Edit::Add(target, value));
                    ui.close();
                }
            };
            item(LaneTarget::Volume, "Volume", track.mix.gain.into());
            item(LaneTarget::Pan, "Pan", track.mix.pan.into());
            for s in &track.sends {
                if let Some(bus) = project.bus(s.bus) {
                    item(
                        LaneTarget::Send { bus: s.bus },
                        &format!("Send · {}", bus.name),
                        s.level.into(),
                    );
                }
            }
            for (slot, bank) in banks {
                for (i, p) in bank.info.iter().enumerate().filter(|(_, p)| p.automatable) {
                    let source =
                        slot.map_or_else(|| "Instrument".into(), |id| format!("Insert {}", id.0));
                    item(
                        LaneTarget::Parameter {
                            insert: *slot,
                            id: p.id,
                        },
                        &format!("{source} · {}", p.name),
                        bank.value(i),
                    );
                }
            }
        });
    probe::identify(&menu.response, &id);
    if add.is_some() {
        filter.clear();
    }
    add
}

struct Graph {
    axis: Axis,
    range: (f64, f64),
}

impl Graph {
    fn area(&self) -> Rect {
        self.axis.rect.shrink2(egui::Vec2::Y * SPACE_SM)
    }

    fn pos(&self, point: LanePoint) -> Pos2 {
        let t = (point.value - self.range.0) / (self.range.1 - self.range.0);
        let y = egui::lerp(
            self.area().bottom()..=self.area().top(),
            t.clamp(0., 1.) as f32,
        );
        pos2(self.axis.x(point.tick), y)
    }

    fn hit(&self, line: &TimelineLane, at: Pos2) -> Option<usize> {
        line.points
            .iter()
            .enumerate()
            .filter_map(|(i, &point)| {
                let p = self.pos(point);
                let d = p.distance(at);
                (self.axis.rect.contains(p) && d <= SPACE_SM).then_some((i, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    fn gesture(
        &self,
        response: &Response,
        line: &TimelineLane,
        frame: &LaneFrame<'_>,
        owner: &Owner,
    ) -> Option<(Vec<LanePoint>, Option<usize>)> {
        let button = PointerButton::Primary;
        let secondary = PointerButton::Secondary;
        let ctx = &response.ctx;
        let target = (
            owner.clone(),
            line.target,
            self.range,
            self.axis.first,
            self.axis.span,
            self.axis.rect,
            egui::Id::unique(("timeline.snap", frame.grid)),
        );
        let allowed = kit::press_target(response, target.clone(), button).is_some();
        let remove = kit::press_target(response, (target,), secondary).is_some();
        let pos = response.interact_pointer_pos()?;
        if response.clicked_by(secondary) && remove {
            let at = self.hit(line, pos)?;
            let mut points = line.points.clone();
            points.remove(at);
            return Some((points, None));
        }
        if !allowed
            || !(response.dragged_by(button)
                || response.drag_stopped_by(button)
                || response.clicked_by(button))
        {
            return None;
        }
        let anchor = response.id.with("automation.pointer");
        if response.drag_started_by(button) {
            let start = ctx.input(|i| (i.pointer.press_origin(), i.modifiers.alt));
            ctx.data_mut(|d| d.insert_temp(anchor, start));
        }
        let (start, bend) = if response.clicked_by(button) {
            (pos, false)
        } else {
            let (start, alt) = ctx.data(|d| d.get_temp::<(Option<Pos2>, bool)>(anchor))?;
            (start?, alt)
        };
        let mut points = line.points.clone();
        let mut curve = 0.;
        let area = self.area();
        let focus = if bend {
            let tick = self.axis.at(start.x);
            let next = points.partition_point(|p| f64::from(p.tick) <= tick);
            let prev = next.checked_sub(1)?;
            let delta = points.get(next)?.value - points[prev].value;
            if delta == 0. {
                return None;
            }
            let dy = f64::from((start.y - pos.y) / area.height());
            points[prev].curve = (points[prev].curve
                + 4. * dy * (self.range.1 - self.range.0) / delta)
                .clamp(-1., 1.);
            Some(prev)
        } else {
            if let Some(i) = self.hit(line, start) {
                if response.clicked_by(button) {
                    return None;
                }
                curve = points.remove(i).curve;
            }
            let tick = geometry::snap(
                self.axis.at(pos.x.clamp(area.left(), area.right())),
                frame.grid,
            );
            let t = f64::from(((area.bottom() - pos.y) / area.height()).clamp(0., 1.));
            let value = self.range.0 + (self.range.1 - self.range.0) * t;
            let point = LanePoint { tick, value, curve };
            Some(match points.binary_search_by_key(&tick, |p| p.tick) {
                Ok(i) => {
                    points[i] = point;
                    i
                }
                Err(i) => {
                    points.insert(i, point);
                    i
                }
            })
        };
        (points != line.points).then_some((points, focus))
    }

    fn edit(
        &self,
        ui: &mut Ui,
        base: &str,
        frame: &LaneFrame<'_>,
        owner: &Owner,
        line: &TimelineLane,
        playhead: Option<u64>,
    ) -> Option<Edit> {
        let rect = self.axis.rect;
        let response = ui.interact(rect, ui.make_persistent_id(base), Sense::click_and_drag());
        probe::identify(&response, &format!("{base}.graph"));
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, "Timeline automation"));
        let track = owner.1.id;
        let pass = frame
            .view
            .session
            .perf
            .writing
            .as_ref()
            .filter(|p| p.contains(track, line.target));
        let gesture = pass
            .is_none()
            .then(|| self.gesture(&response, line, frame, owner))
            .flatten();
        let focus = gesture.as_ref().and_then(|(_, i)| *i);
        let preview = gesture.map(|(points, _)| TimelineLane {
            points,
            target: line.target,
            enabled: line.enabled,
            mode: line.mode,
        });
        let shown = preview.as_ref().unwrap_or(line);
        let paint = ui.painter_at(rect);
        let ink = if line.enabled {
            TRACKS[usize::from(owner.1.color)].1
        } else {
            TEXT_MUTED
        };
        for bar in frame.meter.bar_of(self.axis.first as u64)
            ..=frame
                .meter
                .bar_of((self.axis.first + self.axis.span) as u64)
        {
            let x = self.axis.x(frame.meter.tick_of_bar(bar) as f64);
            paint.vline(x, rect.y_range(), Stroke::new(HAIRLINE, LINE));
        }
        if let Some(tick) = playhead {
            paint.vline(
                self.axis.x(tick as f64),
                rect.y_range(),
                Stroke::new(HAIRLINE, TEXT),
            );
        }
        if let Some(pass) = pass {
            let tick = super::super::transport::position(frame.handle, frame.view).1 as u64;
            let writing = pass.holding(track, line.target, tick).is_some();
            let status = if writing {
                "Writing"
            } else {
                mode_name(line.mode)
            };
            ui.ctx()
                .accesskit_node_builder(response.id, |node| node.set_value(status));
            if let Some(region) = frame.project.loop_region
                && let Some(arm) = frame.view.session.perf.automation_arm
                && (arm.punch_in || arm.punch_out)
            {
                let mut band = rect;
                if arm.punch_in {
                    band.min.x = self.axis.x(f64::from(region.start));
                }
                if arm.punch_out {
                    band.max.x = self.axis.x(f64::from(region.end));
                }
                if band.is_positive() {
                    paint.rect_filled(band, RADIUS_MARKER, METER_CLIP.gamma_multiply(0.1));
                }
            }
            self.paint(&paint, line, ink.gamma_multiply(0.38));
            if let Some(ride) = pass.preview(track, line.target, tick.saturating_add(1)) {
                let written = pass.written_ticks(track, line.target, tick.saturating_add(1));
                self.paint_line(&paint, &ride, ink, written);
            }
            paint.text(
                rect.left_top() + vec2(SPACE_SM, SPACE_XS),
                Align2::LEFT_TOP,
                status,
                FontId::proportional(CAPTION),
                if writing { METER_CLIP } else { TEXT },
            );
            return None;
        }
        self.paint(&paint, shown, ink);
        if frame.agent_preview
            && let Some(lane) = frame
                .upcoming
                .and_then(|u| u.project.track(owner.1.id))
                .and_then(|t| t.automation_lanes.iter().find(|l| l.target == line.target))
            && lane.as_ref() != line
        {
            self.paint(&paint, lane, AGENT);
        }
        for &p in &shown.points {
            let center = self.pos(p);
            if rect.contains(center) {
                let r = Rect::from_center_size(center, egui::Vec2::splat(SPACE_MD));
                probe::mark(
                    ui,
                    format!("{base}.point.{}", p.tick),
                    format!("{} · {:.3}", p.tick, p.value),
                    r,
                );
            }
        }
        if let Some(pos) = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
        {
            let nearest = focus.or_else(|| self.hit(shown, pos));
            if let Some(i) = nearest {
                let p = shown.points[i];
                let text = format!("{} · {:.3}", p.tick, p.value);
                let center = self.pos(p);
                let rect = Rect::from_center_size(center, vec2(SPACE_XXXL * 3., SPACE_XL));
                let at = pos2(
                    (center.x - rect.width() / 2.).clamp(
                        self.axis.rect.left(),
                        (self.axis.rect.right() - rect.width()).max(self.axis.rect.left()),
                    ) + rect.width() / 2.,
                    if center.y < self.axis.rect.center().y {
                        center.y + SPACE_XL
                    } else {
                        center.y - SPACE_XL
                    },
                );
                let tooltip = rect.translate(at - center);
                ui.ctx()
                    .accesskit_node_builder(response.id, |node| node.set_value(text.clone()));
                paint.rect_filled(tooltip, RADIUS_SMALL, CONTROL);
                paint.text(
                    at,
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(CAPTION),
                    TEXT,
                );
            }
        }
        if response.clicked() || response.secondary_clicked() || response.drag_stopped() {
            preview.map(|l| Edit::Points(l.points))
        } else {
            None
        }
    }

    fn paint(&self, paint: &Painter, line: &TimelineLane, ink: Color32) {
        self.paint_line(paint, line, ink, |_| false);
    }

    fn paint_line(
        &self,
        paint: &Painter,
        line: &TimelineLane,
        ink: Color32,
        written: impl Fn(u32) -> bool,
    ) {
        let color = |tick| if written(tick) { METER_CLIP } else { ink };
        let Some(first) = line.points.first() else {
            return;
        };
        let rect = self.axis.rect;
        let stroke = Stroke::new(STROKE_WIDTH, ink);
        let start = self.pos(*first);
        if start.x > rect.left() {
            paint.hline(rect.left()..=start.x.min(rect.right()), start.y, stroke);
        }
        for pair in line.points.windows(2) {
            let a = self.pos(pair[0]);
            let b = self.pos(pair[1]);
            if a.x > rect.right() || b.x < rect.left() {
                continue;
            }
            let ink = color(pair[0].tick);
            let stroke = Stroke::new(STROKE_WIDTH, ink);
            let middle = a.lerp(b, 0.5);
            let control = pos2(middle.x, middle.y + (b.y - a.y) * pair[0].curve as f32 / 2.);
            paint.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                [a, control, b],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
            if b.x - a.x > SPACE_XXL {
                paint.circle_stroke(
                    middle.lerp(control, 0.5),
                    SPACE_XS,
                    Stroke::new(HAIRLINE, ink),
                );
            }
        }
        if let Some(last) = line.points.last() {
            let p = self.pos(*last);
            if p.x < rect.right() {
                paint.hline(p.x.max(rect.left())..=rect.right(), p.y, stroke);
            }
        }
        for &point in &line.points {
            let p = self.pos(point);
            if rect.contains(p) {
                paint.circle_filled(p, SPACE_XS, color(point.tick));
            }
        }
    }
}

pub(super) fn envelope(
    paint: &Painter,
    axis: Axis,
    rect: Rect,
    placement: Placement,
    len: u32,
    env: &crate::model::Automation,
) {
    if len == 0 || env.points.is_empty() {
        return;
    }
    let (lo, hi) = env
        .points
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
            (lo.min(p.value), hi.max(p.value))
        });
    let body = rect.with_min_y(rect.center().y).shrink(SPACE_XS);
    let at = |x: f32| {
        let local = (axis.at(x) - f64::from(placement.start) + f64::from(placement.offset))
            .rem_euclid(f64::from(len));
        let t = if hi > lo {
            (env.value_at(local).unwrap_or(lo) - lo) / (hi - lo)
        } else {
            0.5
        };
        pos2(x, egui::lerp(body.bottom()..=body.top(), t as f32))
    };
    let clip = body.intersect(paint.clip_rect());
    let mut x = clip.left();
    while x < clip.right() {
        paint.line_segment(
            [at(x), at((x + SPACE_XS).min(clip.right()))],
            Stroke::new(HAIRLINE, TEXT),
        );
        x += SPACE_SM;
    }
}
