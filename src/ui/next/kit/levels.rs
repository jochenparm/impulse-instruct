//! Mixer and device controls. Public values use the unit interval.

use super::{font, named, outline, tokens};
use egui::{
    Align2, Color32, Direction, EventFilter, FontId, Key, Rect, Response, Role, Sense, Shape,
    Stroke, Ui, Vec2, WidgetInfo,
    accesskit::{Action, ActionData},
    pos2, vec2,
};

const VALUE_STEP: f32 = 0.01;

pub fn fader(ui: &mut Ui, id: &str, name: &str, value: &mut f32) -> Response {
    named(ui, id, name, |ui| {
        ui.spacing_mut().slider_width = tokens::METER_LENGTH;
        ui.spacing_mut().slider_rail_height = tokens::FADER_RAIL_WIDTH;
        ui.visuals_mut().widgets.inactive.fg_stroke =
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG);
        ui.visuals_mut().widgets.inactive.bg_fill = tokens::CONTROL;
        ui.visuals_mut().widgets.inactive.corner_radius = tokens::RADIUS_SMALL.into();
        let slider = egui::Slider::new(value, 0.0..=1.0)
            .vertical()
            .show_value(false)
            .step_by(f64::from(VALUE_STEP))
            .handle_shape(egui::style::HandleShape::Rect {
                aspect_ratio: tokens::FADER_CAP_HEIGHT / tokens::BUTTON_HEIGHT,
            });
        ui.add(slider)
    })
}

/// A level growing in the specified direction. The lit segments change colour
/// at the hot and clip thresholds while the unlit rail remains visible.
pub fn meter(ui: &mut Ui, id: &str, name: &str, direction: Direction, level: f32) -> Response {
    let level = level.clamp(0.0, 1.0);
    named(ui, id, name, |ui| {
        let horizontal = matches!(direction, Direction::LeftToRight | Direction::RightToLeft);
        let size = if horizontal {
            vec2(tokens::METER_LENGTH, tokens::METER_THICKNESS)
        } else {
            vec2(tokens::METER_THICKNESS, tokens::METER_LENGTH)
        };
        let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, tokens::RADIUS_SMALL, tokens::GROUND);
        let reverse = matches!(direction, Direction::BottomUp | Direction::RightToLeft);
        let point = |fraction| if reverse { 1.0 - fraction } else { fraction };
        for (start, end, color) in [
            (0.0, 0.68, tokens::METER_SAFE),
            (0.68, 0.86, tokens::METER_HOT),
            (0.86, 1.0, tokens::METER_CLIP),
        ] {
            if level <= start {
                break;
            }
            let a = point(start);
            let b = point(level.min(end));
            let region = if horizontal {
                Rect::from_two_pos(
                    pos2(rect.left() + rect.width() * a, rect.top()),
                    pos2(rect.left() + rect.width() * b, rect.bottom()),
                )
            } else {
                Rect::from_two_pos(
                    pos2(rect.left(), rect.top() + rect.height() * a),
                    pos2(rect.right(), rect.top() + rect.height() * b),
                )
            };
            painter.rect_filled(region, egui::CornerRadius::ZERO, color);
        }
        response.widget_info(|| WidgetInfo::labeled(Role::Meter, response.enabled(), name));
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_numeric_value(f64::from(level));
            node.set_min_numeric_value(0.0);
            node.set_max_numeric_value(1.0);
        });
        response
    })
}

pub fn knob(ui: &mut Ui, id: &str, name: &str, value: &mut f32, color: Color32) -> Response {
    parameter_knob(ui, id, name, value, color, KnobFace::default())
}

/// A device may modulate part of its parameter range or have a change queued
/// for the next bar. Both decorations describe published project data.
#[derive(Default)]
pub struct KnobFace<'a> {
    pub hover_keys: bool,
    pub readout: Option<&'a str>,
    pub modulation: Option<(f32, f32)>,
    pub upcoming: bool,
    pub step: Option<f32>,
}

pub fn parameter_knob(
    ui: &mut Ui,
    id: &str,
    name: &str,
    value: &mut f32,
    color: Color32,
    face: KnobFace<'_>,
) -> Response {
    let step = face.step.unwrap_or(VALUE_STEP);
    named(ui, id, name, |ui| {
        let mut job = egui::text::LayoutJob::simple_singleline(
            name.into(),
            FontId::proportional(tokens::CAPTION),
            tokens::TEXT,
        );
        if face.readout.is_some() {
            job.wrap.max_rows = 1;
            job.wrap.max_width = (tokens::DEVICE_CARD_WIDTH - tokens::SPACE_SM * 3.0) / 4.0;
        }
        let label = ui.painter().layout_job(job);
        let size = vec2(
            tokens::KNOB_SIZE.max(label.size().x),
            tokens::KNOB_SIZE + label.size().y + tokens::CAPTION + tokens::SPACE_XS,
        );
        let (rect, mut response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        if response.enabled() {
            let before = *value;
            if response.dragged() {
                let delta = response.drag_delta();
                *value += (delta.x - delta.y) / tokens::METER_LENGTH;
            }
            let focused = response.has_focus();
            if focused {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        response.id,
                        EventFilter {
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            ..Default::default()
                        },
                    )
                });
            }
            let hover_keys =
                face.hover_keys && response.hovered() && ui.memory(|m| m.focused().is_none());
            let wasd = ui.ctx().data(|d| {
                d.get_temp::<bool>(egui::Id::unique("wasd_as_arrows"))
                    .unwrap_or(false)
            });
            ui.input(|input| {
                let mut up = input.num_accesskit_action_requests(response.id, Action::Increment);
                let mut down = input.num_accesskit_action_requests(response.id, Action::Decrement);
                if focused || hover_keys {
                    if wasd {
                        up += input.num_presses(Key::D);
                        down += input.num_presses(Key::A);
                    }
                    up += input.num_presses(Key::ArrowUp) + input.num_presses(Key::ArrowRight);
                    down += input.num_presses(Key::ArrowDown) + input.num_presses(Key::ArrowLeft);
                    if focused && input.key_pressed(Key::Home) {
                        *value = 0.0;
                    }
                    if focused && input.key_pressed(Key::End) {
                        *value = 1.0;
                    }
                }
                *value += (up as f32 - down as f32) * step;
                for request in input.accesskit_action_requests(response.id, Action::SetValue) {
                    if let Some(ActionData::NumericValue(requested)) = request.data
                        && requested.is_finite()
                    {
                        *value = requested as f32;
                    }
                }
            });
            *value = value.clamp(0.0, 1.0);
            if *value != before {
                response.mark_changed();
            }
        }

        let center = pos2(
            rect.center().x,
            rect.top() + label.size().y + tokens::KNOB_SIZE * 0.5,
        );
        let radius = tokens::KNOB_SIZE * 0.5 - tokens::SPACE_XS;
        let painter = ui.painter();
        let direction =
            |fraction: f32| Vec2::angled(std::f32::consts::PI * (0.75 + 1.5 * fraction));
        let arc = |end: f32, color| {
            let points = (0..=32)
                .map(|i| center + direction(end * i as f32 / 32.0) * radius)
                .collect();
            painter.add(Shape::line(points, Stroke::new(tokens::SPACE_XS, color)));
        };
        arc(1.0, tokens::GROUND);
        arc(*value, color);
        if let Some((low, high)) = face.modulation {
            let outer = radius + tokens::STROKE_WIDTH;
            for i in 0..=32 {
                let t = i as f32 / 32.0;
                if (low..=high).contains(&t) {
                    painter.circle_filled(
                        center + direction(t) * outer,
                        tokens::HAIRLINE,
                        tokens::TEXT,
                    );
                }
            }
        }
        if face.upcoming {
            painter.circle_stroke(
                center,
                radius + tokens::SPACE_XS,
                Stroke::new(tokens::HAIRLINE, tokens::AGENT),
            );
        }
        let face_radius = radius - tokens::SPACE_XS;
        let body = Rect::from_center_size(center, Vec2::splat(face_radius * 2.0));
        painter.add(tokens::CONTROL_SHADOW.as_shape(body, tokens::RADIUS_PILL));
        painter.circle(
            center,
            face_radius,
            tokens::CONTROL,
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
        );
        let pointer = direction(*value);
        painter.line_segment(
            [
                center + pointer * face_radius * 0.3,
                center + pointer * face_radius * 0.94,
            ],
            Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
        );
        painter.galley(
            pos2(center.x - label.size().x * 0.5, rect.top()),
            label,
            tokens::TEXT,
        );
        painter.text(
            rect.center_bottom(),
            Align2::CENTER_BOTTOM,
            face.readout
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{:.0}%", *value * 100.0)),
            FontId::new(tokens::CAPTION, font::numeric_medium()),
            tokens::TEXT_MUTED,
        );
        outline(ui, &response, tokens::RADIUS_SMALL);
        response.widget_info(|| WidgetInfo::slider(response.enabled(), f64::from(*value), name));
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_min_numeric_value(0.0);
            node.set_max_numeric_value(1.0);
            node.set_numeric_value_step(f64::from(step));
            if let Some(readout) = face.readout {
                node.set_value(readout);
            }
            if response.enabled() {
                node.add_action(Action::SetValue);
                if *value > 0.0 {
                    node.add_action(Action::Decrement);
                }
                if *value < 1.0 {
                    node.add_action(Action::Increment);
                }
            }
        });
        response
    })
}
