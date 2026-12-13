//! Two independently selectable MIDI lanes share the roll's time axis and grid.
use super::{Axis, Clip, ClipView, Command, PitchEdit, control, kit, marked, tokens};
use crate::model::{MidiLane, MidiPoint, MidiShape};
use egui::{
    ComboBox, DragValue, Key, PointerButton, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2,
};
use std::{collections::BTreeSet, sync::Arc};

pub(super) const LABEL_WIDTH: f32 = tokens::CLIP_WIDTH;
const HEIGHT: f32 = tokens::SPACE_XL * 2.0;
const RADIUS: f32 = tokens::SPACE_XS;
const CUTOFF: MidiLane = MidiLane::Control { controller: 74 };

pub(super) struct Lanes {
    rows: [MidiLane; 2],
    drag: Option<Drag>,
    precise: Option<Precise>,
}

struct Precise {
    row: usize,
    lane: MidiLane,
    point: MidiPoint,
    value: i16,
    len: u32,
}

struct Drag {
    row: usize,
    origin: Pos2,
    hit: Option<MidiPoint>,
    step: bool,
}

impl Lanes {
    pub fn new(clip: &Clip) -> Self {
        let lanes = clip.midi_lanes();
        let mut existing = lanes.keys().copied();
        let first = existing.next().unwrap_or(CUTOFF);
        let second = existing.next().unwrap_or(if first == MidiLane::PitchBend {
            CUTOFF
        } else {
            MidiLane::PitchBend
        });
        Self {
            rows: [first, second],
            drag: None,
            precise: None,
        }
    }

    pub fn row_height(ui: &Ui) -> f32 {
        ((ui.available_height() - tokens::ROW_HEIGHT) * 0.5 - ui.spacing().item_spacing.y)
            .clamp(tokens::ROW_HEIGHT, HEIGHT)
    }

    pub fn cancel(&mut self) {
        self.drag = None;
        self.precise = None;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        ctx: &ClipView<'_>,
        axis: Axis,
        snap: u32,
        height: f32,
        edits: &mut Vec<PitchEdit>,
    ) {
        if ui.input(|i| !i.focused || i.key_pressed(Key::Escape)) {
            self.cancel();
        }
        let lanes = ctx
            .clip
            .midi
            .iter()
            .map(|m| m.lane)
            .collect::<BTreeSet<_>>();
        for (row, lane) in self.rows.iter_mut().enumerate() {
            ui.push_id(("midi", row), |ui| {
                let (outer, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
                let area = Rect::from_x_y_ranges(axis.rect.x_range(), outer.y_range());
                let id = ctx.id(&format!("midi.{row}"));
                let mut label = outer;
                label.max.x = area.left() - tokens::SPACE_XS;
                label.min.y += (height - tokens::BUTTON_HEIGHT) * 0.5;
                let mut chooser = ui.new_child(egui::UiBuilder::new().max_rect(label));
                selector(&mut chooser, &id, lane, lanes.iter().copied());
                let lane = *lane;
                let before = Arc::new(ctx.clip.midi_lane(lane).collect::<Vec<_>>());
                let len = ctx.clip.len;
                let graph = Graph {
                    axis,
                    area,
                    lane,
                    len,
                    snap,
                };
                let response = control(
                    ui.interact(area, ui.scope_id().with("curve"), Sense::click_and_drag()),
                    &id,
                    &format!("Edit {lane}"),
                );
                let button = ui.input(|i| {
                    if i.pointer.secondary_down() || i.pointer.secondary_released() {
                        PointerButton::Secondary
                    } else {
                        PointerButton::Primary
                    }
                });
                let target = (lane, len, axis.first, axis.span, area, snap, before.clone());
                let valid = kit::press_target(&response, target, button).is_some();
                let mut points = before.clone();
                let mut commit = false;
                if valid && let Some(origin) = super::super::time::primary_press(&response) {
                    self.drag = Some(Drag {
                        row,
                        origin,
                        hit: graph.hit(&points, origin),
                        step: ui.input(|i| i.modifiers.shift),
                    });
                }
                if let Some(drag) = self.drag.as_ref().filter(|d| d.row == row) {
                    let released = ui.input(|i| i.pointer.primary_released());
                    if valid && let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                        graph.edit(Arc::make_mut(&mut points), drag, p);
                        commit = released;
                    }
                    if !valid || released || !ui.input(|i| i.pointer.primary_down()) {
                        self.drag = None;
                    }
                }
                if valid
                    && response.secondary_clicked()
                    && let Some(p) = response.interact_pointer_pos()
                    && let Some(hit) = graph.hit(&points, p)
                {
                    Arc::make_mut(&mut points).retain(|point| point.tick != hit.tick);
                    commit = true;
                }
                if valid && response.clicked_by(PointerButton::Primary)
                    && !ui.input(|i| i.modifiers.shift)
                    && points == before
                    && let Some(p) = response.interact_pointer_pos()
                    && let Some(point) = graph.hit(&before, p) {
                    self.precise = Some(Precise { row, lane, point, value: point.value, len });
                }
                if let Some(mut edit) = self.precise.take_if(|e| e.row == row)
                    && edit.lane == lane && edit.len == len
                    && let Some(index) = before.iter().position(|p| *p == edit.point)
                {
                    let dialog = egui::Modal::new(ui.make_persistent_id("value")).show(ui.ctx(), |ui| {
                        ui.heading(format!("{lane} · tick {}", edit.point.tick));
                        control(ui.add(DragValue::new(&mut edit.value).range(lane.range())), &format!("{id}.value"), "MIDI value");
                        kit::button(ui, &format!("{id}.apply"), "Apply").clicked()
                    });
                    if dialog.inner {
                        if edit.value != edit.point.value {
                            Arc::make_mut(&mut points)[index] = MidiPoint::new(edit.point.tick, edit.value, edit.point.shape);
                            commit = true;
                        }
                    } else if !dialog.should_close() {
                        self.precise = Some(edit);
                    }
                }
                graph.paint(ui, ctx, &id, &points);
                if let Some(p) = response.hover_pos() {
                    let value = graph
                        .hit(&points, p)
                        .map_or_else(|| graph.value(p.y), |hit| hit.value);
                    let help = "Click to add, drag to move, right-click to remove.\n\
                        Click a point for an exact value. Shift+click switches between a line and a step. Programs always step.";
                    response.on_hover_text_at_pointer(format!("{lane} · {value}\n{help}"));
                }
                if commit && points != before {
                    let points = Arc::unwrap_or_clone(points);
                    let cmd = Command::SetMidiLane {
                        clip: ctx.clip.id,
                        lane,
                        points,
                        allow_tail: true,
                    };
                    let reply = ctx.submit(&format!("Edit {lane}"), cmd, move |_, clip| {
                        clip.len == len && clip.midi_lane(lane).eq(before.iter().copied())
                    });
                    edits.push(PitchEdit {
                        reply,
                        select_created: false,
                    });
                }
            });
        }
    }
}

fn selector(ui: &mut Ui, id: &str, lane: &mut MidiLane, existing: impl Iterator<Item = MidiLane>) {
    use MidiLane::*;
    let choices = [
        (Control { controller: 74 }, "CC"),
        (PitchBend, "Pitch bend"),
        (ChannelPressure, "Aftertouch"),
        (PolyPressure { key: 60 }, "Key pressure"),
        (Program, "Program"),
    ];
    let name = match *lane {
        Control { controller: 74 } => "CC 74 · Cutoff".to_owned(),
        Control { controller } => format!("CC {controller}"),
        PitchBend => "Pitch bend".into(),
        ChannelPressure => "Aftertouch".into(),
        PolyPressure { key } => format!("Pressure {key}"),
        Program => "Program".into(),
    };
    let popup = ComboBox::from_id_salt("lane")
        .width(ui.available_width())
        .truncate()
        .selected_text(name)
        .show_ui(ui, |ui| {
            let number = match lane {
                Control { controller } => Some((controller, "Controller ")),
                PolyPressure { key } => Some((key, "Key ")),
                _ => None,
            };
            if let Some((n, prefix)) = number {
                control(
                    ui.add(DragValue::new(n).prefix(prefix).range(0..=127)),
                    &format!("{id}.number"),
                    "Controller or key number",
                );
                ui.separator();
            }
            for (choice, name) in choices {
                control(
                    ui.selectable_value(lane, choice, name),
                    &format!("{id}.{name}"),
                    name,
                );
            }
            for (i, active) in existing.enumerate() {
                if i == 0 {
                    ui.separator();
                }
                ui.selectable_value(lane, active, active.to_string());
            }
        });
    control(
        popup.response,
        &format!("{id}.select"),
        &format!("Lane · {lane}"),
    );
}

struct Graph {
    axis: Axis,
    area: Rect,
    lane: MidiLane,
    len: u32,
    snap: u32,
}

impl Graph {
    fn y(&self, value: i16) -> f32 {
        let range = self.lane.range();
        let rect = self.area.shrink(RADIUS);
        egui::remap(
            value as f32,
            *range.start() as f32..=*range.end() as f32,
            rect.bottom()..=rect.top(),
        )
    }

    fn value(&self, y: f32) -> i16 {
        let range = self.lane.range();
        let rect = self.area.shrink(RADIUS);
        if self.lane == MidiLane::PitchBend && (y - rect.center().y).abs() <= tokens::HAIRLINE {
            return 0;
        }
        egui::remap_clamp(
            y,
            rect.top()..=rect.bottom(),
            *range.end() as f32..=*range.start() as f32,
        )
        .round() as i16
    }

    fn position(&self, point: MidiPoint) -> Pos2 {
        pos2(self.axis.x(point.tick), self.y(point.value))
    }

    fn hit(&self, points: &[MidiPoint], pos: Pos2) -> Option<MidiPoint> {
        points
            .iter()
            .copied()
            .filter(|p| p.tick < self.len)
            .map(|p| (p, self.position(p)))
            .filter(|(_, center)| self.area.contains(*center))
            .map(|(p, center)| (p, center.distance(pos)))
            .filter(|(_, d)| *d <= RADIUS * 2.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(p, _)| p)
    }

    fn edit(&self, points: &mut Vec<MidiPoint>, drag: &Drag, pos: Pos2) {
        let mut tick = self.axis.tick(pos.x, self.len) / self.snap * self.snap;
        let mut value = self.value(pos.y);
        let mut step = drag.step;
        if let Some(hit) = drag.hit {
            let delta = pos - drag.origin;
            if delta.length() < tokens::SPACE_XS {
                if !drag.step || self.lane == MidiLane::Program {
                    return;
                }
                tick = hit.tick;
                value = hit.value;
            } else {
                if delta.x.abs() < tokens::SPACE_XS {
                    tick = hit.tick;
                }
                value = self.value(self.y(hit.value) + delta.y);
            }
            step ^= hit.shape == MidiShape::Step;
            points.retain(|p| p.tick != hit.tick);
        }
        let shape = if step || self.lane == MidiLane::Program {
            MidiShape::Step
        } else {
            MidiShape::Linear
        };
        let point = MidiPoint::new(tick, value, shape);
        match points.binary_search_by_key(&tick, |p| p.tick) {
            Ok(i) => points[i] = point,
            Err(i) => points.insert(i, point),
        }
    }

    fn paint(&self, ui: &Ui, ctx: &ClipView<'_>, id: &str, points: &[MidiPoint]) {
        ctx.grid_lines(ui, self.area, self.axis, None);
        let painter = ui.painter_at(self.area);
        let zero = self.y(0);
        if self.lane == MidiLane::PitchBend {
            painter.extend(Shape::dashed_line(
                &[pos2(self.area.left(), zero), pos2(self.area.right(), zero)],
                Stroke::new(tokens::HAIRLINE, tokens::TEXT_MUTED),
                tokens::SPACE_XS,
                tokens::SPACE_XS,
            ));
        }
        let line = Stroke::new(tokens::STROKE_WIDTH, ctx.color);
        for (i, &point) in points
            .iter()
            .enumerate()
            .take_while(|(_, p)| p.tick < self.len)
        {
            let from = self.position(point);
            let to = points
                .get(i + 1)
                .map(|p| self.position(*p))
                .unwrap_or(pos2(self.axis.x(self.len), from.y));
            if from.x > self.area.right() || to.x < self.area.left() {
                continue;
            }
            let end = if point.shape == MidiShape::Step {
                pos2(to.x, from.y)
            } else {
                to
            };
            let base = pos2(from.x, zero);
            let fill = ctx.color.gamma_multiply(0.16);
            let bottom = pos2(end.x, zero);
            if (from.y - zero) * (end.y - zero) < 0.0 {
                let x = egui::remap(zero, from.y..=end.y, from.x..=end.x);
                let centre = pos2(x, zero);
                painter.add(Shape::convex_polygon(
                    vec![base, from, centre],
                    fill,
                    Stroke::NONE,
                ));
                painter.add(Shape::convex_polygon(
                    vec![centre, end, bottom],
                    fill,
                    Stroke::NONE,
                ));
            } else {
                painter.add(Shape::convex_polygon(
                    vec![base, from, end, bottom],
                    fill,
                    Stroke::NONE,
                ));
            }
            painter.line_segment([from, end], line);
            if end != to {
                painter.line_segment([end, to], line);
            }
            if from.x < self.area.left() {
                continue;
            }
            painter.circle(
                from,
                RADIUS,
                ctx.color,
                Stroke::new(tokens::HAIRLINE, tokens::GROUND),
            );
            marked(
                ui,
                ("point", point.tick),
                format!("{id}.{}", point.tick),
                || {
                    format!(
                        "{} · {} at tick {} · {:?}",
                        self.lane, point.value, point.tick, point.shape
                    )
                },
                Rect::from_center_size(from, vec2(RADIUS * 2.0, RADIUS * 2.0)).intersect(self.area),
                None,
            );
        }
        if let Some(tick) = ctx.playhead {
            painter.vline(
                self.axis.x(tick),
                self.area.y_range(),
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(lane: MidiLane) -> Graph {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(200.0, HEIGHT));
        Graph {
            axis: Axis {
                first: 0.0,
                span: 960.0,
                rect: area,
            },
            area,
            lane,
            len: 960,
            snap: 120,
        }
    }

    #[test]
    fn bends_and_pressure_have_their_own_ranges_and_programs_hold() {
        for lane in [
            CUTOFF,
            MidiLane::ChannelPressure,
            MidiLane::PolyPressure { key: 83 },
            MidiLane::PitchBend,
            MidiLane::Program,
        ] {
            let g = graph(lane);
            assert_eq!(g.value(g.area.top()), *lane.range().end());
            assert_eq!(g.value(g.area.bottom()), *lane.range().start());
            let mut points = vec![];
            let drag = Drag {
                row: 0,
                hit: None,
                origin: g.area.center(),
                step: false,
            };
            g.edit(&mut points, &drag, drag.origin);
            assert_eq!(points[0].tick, 480);
            assert_eq!(
                points[0].shape == MidiShape::Step,
                lane == MidiLane::Program
            );
            if lane == MidiLane::PitchBend {
                assert_eq!(points[0].value, 0);
            }
        }
    }

    #[test]
    fn only_visible_midi_points_can_be_picked_at_the_edges() {
        let mut g = graph(CUTOFF);
        g.axis.first = 120.0;
        g.axis.span = 480.0;
        for (edge, hidden) in [(120, 119), (600, 601)] {
            let point = MidiPoint::new(edge, 64, MidiShape::Step);
            let outside = MidiPoint::new(hidden, 64, MidiShape::Step);
            let pos = g.position(point);
            assert_eq!(g.hit(&[outside], pos), None);
            assert_eq!(g.hit(&[point], pos), Some(point));
        }
    }

    #[test]
    fn a_vertical_drag_keeps_recorded_timing_and_horizontal_moves_replace_a_single_tick() {
        let g = graph(CUTOFF);
        let hit = MidiPoint::new(103, 53, MidiShape::Step);
        let tail = MidiPoint::new(1090, 25, MidiShape::Linear);
        let mut points = vec![hit, MidiPoint::new(480, 12, MidiShape::Linear), tail];
        let drag = Drag {
            row: 0,
            hit: Some(hit),
            origin: g.position(hit),
            step: false,
        };
        g.edit(&mut points, &drag, drag.origin + vec2(1.0, -50.0));
        assert_eq!(points[0], MidiPoint::new(103, 127, MidiShape::Step));
        g.edit(&mut points, &drag, pos2(110.0, drag.origin.y));
        assert_eq!(points, [MidiPoint::new(480, 53, MidiShape::Step), tail]);
    }
}
