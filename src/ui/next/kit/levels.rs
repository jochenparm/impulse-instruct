//! Mixer and device controls. Public values use the unit interval.

use super::{font, named, outline, tokens};
use egui::{
    Align2, Color32, Direction, EventFilter, FontId, Key, Rect, Response, Role, Sense, Shape,
    Stroke, Ui, Vec2, WidgetInfo,
    accesskit::{Action, ActionData},
    pos2, vec2,
};

const VALUE_STEP: f32 = 0.01;

const FLOOR_DB: f32 = -60.0;
const MAX_GAIN: f32 = 2.0;

/// Fader travel and the stereo rails use the same decibel scale.
fn position(gain: f32) -> f32 {
    ((crate::audio::lin_to_db(gain) - FLOOR_DB) / (crate::audio::lin_to_db(MAX_GAIN) - FLOOR_DB))
        .clamp(0.0, 1.0)
}

fn gain_at(position: f32) -> f32 {
    if position <= 0.0 {
        return 0.0;
    }
    crate::audio::db_to_lin(egui::lerp(
        FLOOR_DB..=crate::audio::lin_to_db(MAX_GAIN),
        position,
    ))
}

fn db_text(gain: f32) -> String {
    if gain > 0.0 {
        format!("{:.1}", crate::audio::lin_to_db(gain))
    } else {
        "−∞".into()
    }
}

fn travel(rect: Rect) -> Rect {
    rect.shrink2(Vec2::Y * (tokens::FADER_CAP_HEIGHT * 0.5))
}

fn fader_at(
    ui: &mut Ui,
    rect: Rect,
    id: &str,
    name: &str,
    value: &mut f32,
    accent: Color32,
) -> Response {
    let rail = travel(rect);
    let mut r = ui.interact(
        rect,
        egui::Id::unique(("next.fader", id)),
        Sense::click_and_drag(),
    );
    let before = *value;
    if r.enabled() {
        if let Some(pos) = r.interact_pointer_pos() {
            let at = egui::remap_clamp(pos.y, rail.bottom()..=rail.top(), 0.0..=1.0);
            *value = gain_at(at) / MAX_GAIN;
        }
        let focused = r.has_focus();
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    r.id,
                    EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
        }
        ui.input(|input| {
            let mut up = input.num_accesskit_action_requests(r.id, Action::Increment);
            let mut down = input.num_accesskit_action_requests(r.id, Action::Decrement);
            if focused {
                up += input.num_presses(Key::ArrowUp);
                down += input.num_presses(Key::ArrowDown);
                if input.key_pressed(Key::Home) {
                    *value = 0.0;
                } else if input.key_pressed(Key::End) {
                    *value = 1.0;
                }
            }
            *value += (up as f32 - down as f32) * VALUE_STEP;
            for request in input.accesskit_action_requests(r.id, Action::SetValue) {
                if let Some(ActionData::NumericValue(n)) = request.data
                    && n.is_finite()
                {
                    *value = n as f32;
                }
            }
        });
        *value = value.clamp(0.0, 1.0);
        if *value != before {
            r.mark_changed();
        }
    }

    let p = ui.painter();
    let track =
        Rect::from_center_size(rail.center(), vec2(tokens::FADER_RAIL_WIDTH, rail.height()));
    p.rect_filled(track, tokens::RADIUS_PILL, tokens::GROUND);
    let y = rail.bottom() - rail.height() * position(*value * MAX_GAIN);
    let cap = Rect::from_center_size(
        pos2(rail.center().x, y),
        vec2(tokens::FADER_CAP_WIDTH, tokens::FADER_CAP_HEIGHT),
    );
    p.add(tokens::CONTROL_SHADOW.as_shape(cap, tokens::FADER_CAP_RADIUS));
    // Keep the bevel inside the cap's rounded silhouette.
    for band in 0..8 {
        let start = band as f32 / 8.0;
        let end = (band + 1) as f32 / 8.0;
        let clip = Rect::from_x_y_ranges(
            cap.x_range(),
            (cap.top() + cap.height() * start)..=(cap.top() + cap.height() * end),
        );
        p.with_clip_rect(p.clip_rect().intersect(clip)).rect_filled(
            cap,
            tokens::FADER_CAP_RADIUS,
            tokens::FADER_CAP_TOP.lerp_to_gamma(tokens::FADER_CAP_BOTTOM, start),
        );
    }
    let marker = cap.shrink2(Vec2::X * tokens::SPACE_XS);
    p.hline(
        marker.x_range(),
        cap.center().y,
        Stroke::new(tokens::STROKE_WIDTH, accent),
    );
    outline(ui, &r, tokens::RADIUS_SMALL);
    r.widget_info(|| WidgetInfo::slider(r.enabled(), f64::from(*value), name));
    let enabled = r.enabled();
    ui.ctx().accesskit_node_builder(r.id, |node| {
        node.set_label(name);
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(1.0);
        node.set_numeric_value_step(f64::from(VALUE_STEP));
        if enabled {
            node.add_action(Action::SetValue);
            if *value < 1.0 {
                node.add_action(Action::Increment);
            }
            if *value > 0.0 {
                node.add_action(Action::Decrement);
            }
        }
    });
    crate::ui::probe::identify(&r, id);
    r
}

pub fn fader(ui: &mut Ui, id: &str, name: &str, value: &mut f32) -> Response {
    let (rect, _) = ui.allocate_exact_size(
        vec2(tokens::FADER_CAP_WIDTH, tokens::METER_LENGTH),
        Sense::hover(),
    );
    fader_at(ui, rect, id, name, value, tokens::TEXT)
}

/// A level growing in the specified direction. The unlit part of each band
/// retains its colour, so the warning range remains visible at silence.
fn meter_at(
    ui: &mut Ui,
    id: &str,
    name: &str,
    rect: Rect,
    direction: Direction,
    level: f32,
    [hot, clip]: [f32; 2],
) -> Response {
    let level = level.clamp(0.0, 1.0);
    let r = ui.interact(rect, egui::Id::unique(("next.meter", id)), Sense::hover());
    let horizontal = matches!(direction, Direction::LeftToRight | Direction::RightToLeft);
    let reverse = matches!(direction, Direction::BottomUp | Direction::RightToLeft);
    let point = |fraction| if reverse { 1.0 - fraction } else { fraction };
    let paint = |a: f32, b: f32, color| {
        if a >= b {
            return;
        }
        let (a, b) = (point(a), point(b));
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
        ui.painter_at(region)
            .rect_filled(rect, tokens::RADIUS_MARKER, color);
    };
    for (start, end, color) in [
        (0.0, hot, tokens::METER_SAFE),
        (hot, clip, tokens::METER_HOT),
        (clip, 1.0, tokens::METER_CLIP),
    ] {
        paint(start, end, tokens::GROUND.lerp_to_gamma(color, 0.14));
        paint(start, end.min(level), color);
    }
    r.widget_info(|| WidgetInfo::labeled(Role::Meter, r.enabled(), name));
    ui.ctx().accesskit_node_builder(r.id, |node| {
        node.set_label(name);
        node.set_numeric_value(f64::from(level));
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(1.0);
    });
    crate::ui::probe::identify(&r, id);
    r
}

pub fn meter(ui: &mut Ui, id: &str, name: &str, direction: Direction, level: f32) -> Response {
    meter_with_length(ui, id, name, direction, level, tokens::METER_LENGTH)
}

pub fn meter_with_length(
    ui: &mut Ui,
    id: &str,
    name: &str,
    direction: Direction,
    level: f32,
    length: f32,
) -> Response {
    let size = if matches!(direction, Direction::LeftToRight | Direction::RightToLeft) {
        vec2(length, tokens::METER_THICKNESS)
    } else {
        vec2(tokens::METER_THICKNESS, length)
    };
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    meter_at(ui, id, name, rect, direction, level, [0.68, 0.86])
}

const STEREO_WIDTH: f32 = tokens::METER_THICKNESS * 2.0 + tokens::STROKE_WIDTH;

/// A stereo pair with independent live and held values, used without a gain fader in Studio.
pub fn stereo_levels(ui: &mut Ui, base: &str, name: &str, levels: Option<([f32; 2], [f32; 2])>) {
    let (meters, _) =
        ui.allocate_exact_size(vec2(STEREO_WIDTH, tokens::METER_LENGTH), Sense::hover());
    stereo_at(ui, meters, base, name, levels);
    if levels.is_some_and(|(live, _)| live.into_iter().any(|v| v > 0.0)) {
        ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
    }
}

fn stereo_at(
    ui: &mut Ui,
    meters: Rect,
    base: &str,
    name: &str,
    levels: Option<([f32; 2], [f32; 2])>,
) {
    let pair_id = format!("{base}.level");
    let pair = ui.interact(
        meters,
        egui::Id::unique(("next.levels", &pair_id)),
        Sense::hover(),
    );
    let mut channel_text = Vec::with_capacity(2);
    for (ch, side) in ["L", "R"].into_iter().enumerate() {
        let channel = Rect::from_min_size(
            pos2(
                meters.left() + ch as f32 * (tokens::METER_THICKNESS + tokens::STROKE_WIDTH),
                meters.top(),
            ),
            vec2(tokens::METER_THICKNESS, meters.height()),
        );
        let (live, held) = levels.map_or((0.0, 0.0), |(live, held)| (live[ch], held[ch]));
        let label = if levels.is_some() {
            format!("{side} {} dBFS, held {} dBFS", db_text(live), db_text(held))
        } else {
            format!("{side}: no audio meter available")
        };
        meter_at(
            ui,
            &format!("{pair_id}.{side}"),
            &format!("{name} {label}"),
            channel,
            Direction::BottomUp,
            position(live),
            [position(crate::audio::db_to_lin(-6.0)), position(1.0)],
        )
        .on_hover_text(&label);
        if held > 0.0 {
            let y = channel.bottom() - channel.height() * position(held);
            ui.painter_at(channel).hline(
                channel.x_range(),
                y,
                Stroke::new(
                    tokens::STROKE_WIDTH,
                    if held > 1.0 {
                        tokens::METER_CLIP
                    } else {
                        tokens::TEXT
                    },
                ),
            );
        }
        channel_text.push(label);
    }
    pair.widget_info(|| {
        WidgetInfo::labeled(Role::Meter, pair.enabled(), format!("{name} stereo level"))
    });
    ui.ctx().accesskit_node_builder(pair.id, |n| {
        n.set_value(if levels.is_some() {
            channel_text.join(" · ")
        } else {
            "No audio meter available for this strip.".into()
        });
    });
    crate::ui::probe::identify(&pair, &pair_id);
}

/// One channel's gain (normalized; 0.5 is unity) and linear stereo levels
/// (live, held). Return the gain gesture so its owner can commit once on release.
pub fn channel_level(
    ui: &mut Ui,
    base: &str,
    name: &str,
    gain: &mut f32,
    accent: Color32,
    levels: Option<([f32; 2], [f32; 2])>,
) -> Response {
    let scale_width = tokens::SPACE_XL;
    let gap = tokens::FADER_RAIL_WIDTH;
    let width = scale_width + tokens::FADER_CAP_WIDTH + STEREO_WIDTH + gap * 2.0;
    let readout_height = tokens::CAPTION + tokens::SPACE_SM;
    let height = (ui.available_height() - readout_height).clamp(
        tokens::FADER_CAP_HEIGHT + tokens::SPACE_XXL,
        tokens::METER_LENGTH,
    );
    let (rect, _) = ui.allocate_exact_size(vec2(width, height + readout_height), Sense::hover());
    let fader = Rect::from_min_size(
        rect.left_top() + Vec2::X * (scale_width + gap),
        vec2(tokens::FADER_CAP_WIDTH, height),
    );
    let rail = travel(fader);
    let font = FontId::new(tokens::CAPTION, font::numeric_medium());
    let mut next_label = rail.top();
    for db in [0, -12, -24, -48] {
        let y = rail.bottom() - rail.height() * position(crate::audio::db_to_lin(db as f32));
        if y < next_label {
            continue;
        }
        next_label = y + tokens::CAPTION + tokens::SPACE_XS;
        ui.painter().text(
            pos2(fader.left() - gap, y),
            Align2::RIGHT_CENTER,
            db,
            font.clone(),
            tokens::TEXT_MUTED,
        );
    }
    let gesture = fader_at(
        ui,
        fader,
        &format!("{base}.gain"),
        &format!("{name} gain"),
        gain,
        accent,
    );
    let meters = Rect::from_min_size(
        pos2(fader.right() + gap, rail.top()),
        vec2(STEREO_WIDTH, rail.height()),
    );
    stereo_at(ui, meters, base, name, levels);
    let readout = format!("{} dB", db_text(*gain * MAX_GAIN));
    let bounds = ui.painter().text(
        rect.center_bottom(),
        Align2::CENTER_BOTTOM,
        &readout,
        font,
        tokens::TEXT,
    );
    let id = format!("{base}.gain.db");
    let label = ui.interact(bounds, ui.make_persistent_id(&id), Sense::hover());
    label.widget_info(|| WidgetInfo::labeled(Role::Label, label.enabled(), &readout));
    crate::ui::probe::identify(&label, &id);
    gesture
}

pub fn knob(ui: &mut Ui, id: &str, name: &str, value: &mut f32, color: Color32) -> Response {
    parameter_knob(ui, id, name, value, color, KnobFace::default())
}

/// A device can show its modulation range and the last or pending agent edit.
#[derive(Default)]
pub struct KnobFace<'a> {
    pub hover_keys: bool,
    /// A small dial and destination name for a mixer's send row.
    pub compact: bool,
    pub readout: Option<&'a str>,
    pub modulation: Option<(f32, f32)>,
    pub agent_ring: bool,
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
        if face.readout.is_some() || face.compact {
            job.wrap.max_rows = 1;
            job.wrap.max_width = (tokens::DEVICE_CARD_WIDTH - tokens::SPACE_SM * 3.0) / 4.0;
        }
        let label = ui.painter().layout_job(job);
        let diameter = if face.compact {
            tokens::SPACE_XL
        } else {
            tokens::KNOB_SIZE
        };
        let readout_height = if face.compact {
            0.0
        } else {
            tokens::CAPTION + tokens::SPACE_XS
        };
        let size = vec2(
            diameter.max(label.size().x),
            diameter + label.size().y + readout_height,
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

        let (dial_top, label_top) = if face.compact {
            (rect.top(), rect.top() + diameter)
        } else {
            (rect.top() + label.size().y, rect.top())
        };
        let center = pos2(rect.center().x, dial_top + diameter * 0.5);
        let radius = diameter * 0.5 - tokens::SPACE_XS;
        let painter = ui.painter();
        let direction =
            |fraction: f32| Vec2::angled(std::f32::consts::PI * (0.75 + 1.5 * fraction));
        let arc = |end: f32, color| {
            let points = (0..=32)
                .map(|i| center + direction(end * i as f32 / 32.0) * radius)
                .collect();
            painter.add(Shape::line(points, Stroke::new(tokens::SPACE_XS, color)));
        };
        // The player ring reaches the sides of the control. Keep the
        // hover and keyboard outline behind it.
        outline(ui, &response, tokens::RADIUS_SMALL);
        arc(1.0, tokens::GROUND);
        arc(*value, color);
        if face.agent_ring {
            painter.circle_stroke(
                center,
                radius + tokens::SPACE_XS - tokens::STROKE_WIDTH * 0.5,
                Stroke::new(tokens::STROKE_WIDTH, tokens::AGENT),
            );
        }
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
            pos2(center.x - label.size().x * 0.5, label_top),
            label,
            tokens::TEXT,
        );
        if !face.compact {
            painter.text(
                rect.center_bottom(),
                Align2::CENTER_BOTTOM,
                face.readout
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{:.0}%", *value * 100.0)),
                FontId::new(tokens::CAPTION, font::numeric_medium()),
                tokens::TEXT_MUTED,
            );
        }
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

#[cfg(test)]
#[path = "levels_tests.rs"]
mod tests;
