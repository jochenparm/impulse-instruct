use super::*;
use crate::{
    api::EngineApi,
    engine::supervisor::{Level, ListenPoint},
};
use egui::{Direction, RichText, Stroke};

#[derive(Clone)]
struct Drag {
    control: String,
    widget: egui::Id,
    value: f32,
}

#[derive(Clone, Default)]
pub(super) struct Edits {
    drag: Option<Drag>,
}

impl Edits {
    /// A drag is a single undo step. Keyboard/accessibility changes commit
    /// immediately because those controls never enter a pointer drag.
    fn adjust(
        &mut self,
        ui: &mut Ui,
        id: &str,
        current: f32,
        draw: impl FnOnce(&mut Ui, &mut f32) -> Response,
    ) -> Option<f32> {
        // A view change or a removed track may hide the widget on release.
        // Keep its draft only while egui owns the gesture or reports its end.
        let ctx = ui.ctx();
        if self.drag.as_ref().is_some_and(|d| {
            !ctx.is_being_dragged(d.widget) && ctx.drag_stopped_id() != Some(d.widget)
        }) {
            self.drag = None;
        }
        let mut v = self
            .drag
            .as_ref()
            .filter(|d| d.control == id)
            .map_or(current, |d| d.value);
        let r = draw(ui, &mut v);
        if r.dragged() {
            self.drag = Some(Drag {
                control: id.to_owned(),
                widget: r.id,
                value: v,
            });
            return None;
        }
        if r.drag_stopped() {
            self.drag = None;
            return (v != current).then_some(v);
        }
        r.changed().then_some(v)
    }
}
fn gain_text(gain: f32) -> String {
    if gain > 0.0 {
        format!("{:.1}", crate::audio::lin_to_db(gain))
    } else {
        "−∞".into()
    }
}
fn fraction(gain: f32) -> f32 {
    ((crate::audio::lin_to_db(gain) + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn stereo(ui: &mut Ui, id: &str, name: &str, level: Option<&Level>) {
    let mut bounds = Rect::NOTHING;
    for (side, suffix) in ["L", "R"].into_iter().enumerate() {
        let text = level.map_or_else(
            || format!("{name} {suffix}: no audio meter available"),
            |l| {
                format!(
                    "{name} {suffix}: {} dBFS, held {} dBFS",
                    gain_text(l.level[side]),
                    gain_text(l.held[side])
                )
            },
        );
        let signal = level.map_or(0.0, |l| fraction(l.level[side]));
        let r = kit::meter(
            ui,
            &format!("{id}.level.{suffix}"),
            &text,
            Direction::BottomUp,
            signal,
        );
        if let Some(l) = level
            && l.held[side] > 0.0
        {
            let y = r.rect.bottom() - r.rect.height() * fraction(l.held[side]);
            ui.painter().line_segment(
                [pos2(r.rect.left(), y), pos2(r.rect.right(), y)],
                Stroke::new(
                    t::STROKE_WIDTH,
                    if l.held[side] > 1.0 {
                        t::METER_CLIP
                    } else {
                        t::TEXT
                    },
                ),
            );
        }
        if signal > 0.0 {
            ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
        }
        bounds = bounds.union(r.rect);
        r.on_hover_text(text);
    }
    let id = format!("{id}.level");
    let pair = ui.interact(bounds, ui.make_persistent_id(&id), egui::Sense::hover());
    pair.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Meter,
            pair.enabled(),
            format!("{name} stereo level"),
        )
    });
    probe::identify(&pair, &id);
    pair.ctx.accesskit_node_builder(pair.id, |node| {
        node.set_value(level.map_or_else(
            || "No audio meter available for this strip.".into(),
            |l| {
                format!(
                    "L {} dBFS, held {} dBFS · R {} dBFS, held {} dBFS",
                    gain_text(l.level[0]),
                    gain_text(l.held[0]),
                    gain_text(l.level[1]),
                    gain_text(l.held[1])
                )
            },
        ));
    });
}

fn switch(ui: &mut Ui, id: &str, short: &str, label: &str, on: bool) -> bool {
    let response = ui
        .selectable_label(on, RichText::new(short).strong())
        .accessible_name(label);
    named(response, id).on_hover_text(label).clicked()
}

pub(super) fn show(
    ui: &mut Ui,
    rect: Rect,
    track: Option<&Track>,
    f: &Frame,
    levels: &[Level],
    engine: &EngineApi,
    edits: &mut Edits,
) -> bool {
    let (id, name, accent, gain, point) = track.map_or_else(
        || {
            (
                "mixer.master".into(),
                "Master",
                t::TEXT_MUTED,
                f.project.master.gain,
                ListenPoint::Master,
            )
        },
        |tr| {
            (
                format!("mixer.track.{}", tr.id.0),
                tr.name.as_str(),
                color(tr),
                tr.mix.gain,
                ListenPoint::Track(tr.id),
            )
        },
    );
    let level = levels.iter().find(|l| l.point == point);
    let mut selected = false;
    ui.painter().rect_filled(rect, t::RADIUS_MEDIUM, t::PANEL);
    let inner = rect.shrink(t::SPACE_XS);
    let mut panel = child(ui, "controls", inner, inner);
    let output = ScrollArea::vertical()
        .id_salt("mixer-controls")
        .auto_shrink([false, false])
        .show(&mut panel, |ui| {
            ui.spacing_mut().item_spacing = vec2(t::SPACE_XS, t::SPACE_XS);
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), t::SPACE_XL),
                Layout::left_to_right(Align::Center),
                |ui| {
                    if let Some(tr) = track {
                        if let Some(owner) = tr.owner.as_deref() {
                            let activity = f.owners.get(owner).map_or("idle", String::as_str);
                            if activity != "idle" {
                                let (dot, _) = ui.allocate_exact_size(
                                    egui::Vec2::splat(t::SPACE_SM),
                                    egui::Sense::hover(),
                                );
                                let opacity = if ui.style().animation_time > 0.0 {
                                    let phase = ui
                                        .input(|i| i.time)
                                        .rem_euclid(f64::from(t::PULSE_SECONDS))
                                        as f32
                                        / t::PULSE_SECONDS;
                                    ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
                                    t::PULSE_MIN_OPACITY
                                        + (1.0 - t::PULSE_MIN_OPACITY)
                                            * (1.0 + (std::f32::consts::TAU * phase).cos())
                                            * 0.5
                                } else {
                                    1.0
                                };
                                ui.painter().circle_filled(
                                    dot.center(),
                                    t::SPACE_XS,
                                    t::AGENT.gamma_multiply(opacity),
                                );
                            }
                            kit::agent_badge(
                                ui,
                                &format!("{id}.owner"),
                                &format!("{owner} · {activity}"),
                            );
                        } else {
                            ui.weak("Unassigned");
                        }
                    } else {
                        ui.strong("Master");
                    }
                },
            );
            ui.horizontal_top(|ui| {
                let control = format!("{id}.gain");
                let change = edits.adjust(ui, &control, gain * 0.5, |ui, v| {
                    kit::fader(ui, &control, &format!("{name} gain"), v)
                });
                if let Some(g) = change {
                    f.handle.user(
                        "Adjust gain",
                        track.map_or(Command::SetMasterGain { gain: g * 2.0 }, |tr| {
                            Command::SetMix {
                                track: tr.id,
                                gain: Some(g * 2.0),
                                pan: None,
                                mute: None,
                                solo: None,
                            }
                        }),
                    );
                }
                stereo(ui, &id, name, level);
                if let Some(tr) = track {
                    let control = format!("{id}.pan");
                    let p = edits.adjust(ui, &control, (tr.mix.pan + 1.0) * 0.5, |ui, v| {
                        kit::knob(ui, &control, "Pan", v, accent)
                    });
                    if let Some(p) = p {
                        f.handle.user(
                            "Adjust pan",
                            Command::SetMix {
                                track: tr.id,
                                gain: None,
                                pan: Some(p * 2.0 - 1.0),
                                mute: None,
                                solo: None,
                            },
                        );
                    }
                }
            });
            ui.monospace(format!("{} dB", gain_text(gain)));
            if let Some(tr) = track {
                ui.horizontal(|ui| {
                    if switch(
                        ui,
                        &format!("{id}.mute"),
                        "M",
                        &format!("Mute {name}"),
                        tr.mix.mute,
                    ) {
                        f.handle.user(
                            "Mute track",
                            Command::SetMix {
                                track: tr.id,
                                gain: None,
                                pan: None,
                                mute: Some(!tr.mix.mute),
                                solo: None,
                            },
                        );
                    }
                    if switch(
                        ui,
                        &format!("{id}.solo"),
                        "S",
                        &format!("Solo {name}"),
                        tr.mix.solo,
                    ) {
                        f.handle.user(
                            "Solo track",
                            Command::SetMix {
                                track: tr.id,
                                gain: None,
                                pan: None,
                                mute: None,
                                solo: Some(!tr.mix.solo),
                            },
                        );
                    }
                    let armed = f.view.session.perf.record == Some(tr.id);
                    if switch(ui, &format!("{id}.arm"), "R", &format!("Arm {name}"), armed) {
                        f.handle.user(
                            "Arm recording",
                            Command::Record {
                                track: (!armed).then_some(tr.id),
                            },
                        );
                    }
                });
                let select = ui.add_sized(
                    vec2(ui.available_width(), t::ROW_HEIGHT),
                    egui::Button::new(RichText::new(name).color(t::GROUND)).fill(accent),
                );
                selected = named(select, &format!("{id}.select")).clicked();
            } else {
                if let Some(stats) = &engine.stats {
                    ui.label(format!("Limiter {:.1} dB", stats.line().limiter_db));
                }
                if let Some(s) = &engine.supervisor
                    && named(ui.small_button("Reset peaks"), "mixer.peaks.reset").clicked()
                {
                    s.reset_levels();
                }
            }
        });
    probe::mark(
        &panel,
        "viewport",
        format_args!("{name} mixer viewport"),
        output.inner_rect,
    );
    selected
}
