use super::kit::icon::Icon;
use super::*;
use crate::{
    api::EngineApi,
    engine::supervisor::{Level, ListenPoint},
};
use egui::RichText;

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
fn owner_card(
    ui: &mut Ui,
    owner: Rect,
    id: &str,
    track: Option<&Track>,
    f: &Frame,
    accent: Color32,
) {
    ui.painter().rect_filled(owner, t::RADIUS_INNER, t::PANEL);
    let owner_inner = owner.shrink2(egui::Vec2::X * t::SPACE_XS);
    let mut card = child(ui, "owner card", owner_inner, owner);
    card.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = t::SPACE_SM;
        let who = track.map_or("Master", |tr| tr.owner.as_deref().unwrap_or("You"));
        let agent = track.is_some_and(|tr| tr.owner.is_some());
        kit::avatar(
            ui,
            &format!("{id}.avatar"),
            who,
            if agent { t::AGENT } else { accent },
        );
        let activity = if agent {
            f.owners.get(who).map_or("idle", String::as_str)
        } else if track.is_none() {
            "as heard"
        } else {
            "Manual"
        };
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            let title =
                ui.add(egui::Label::new(RichText::new(who).size(t::BODY).strong()).truncate());
            let label = format!("{who} · {activity}");
            let r = named(title.accessible_name(&label), &format!("{id}.owner"));
            r.ctx.accesskit_node_builder(r.id, |n| n.set_label(label));
            let active = agent && activity != "idle";
            let mut ink = if active { t::AGENT_TEXT } else { t::TEXT_MUTED };
            if active && ui.style().animation_time > 0.0 {
                let time = ui.input(|i| i.time) as f32;
                let pulse = (time / t::PULSE_SECONDS * std::f32::consts::TAU).cos() * 0.5 + 0.5;
                ink =
                    ink.gamma_multiply(t::PULSE_MIN_OPACITY + pulse * (1.0 - t::PULSE_MIN_OPACITY));
                ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
            }
            ui.label(RichText::new(activity).size(t::CAPTION).color(ink));
        });
    });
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
    let surface = super::super::style::inner_card().shadow(t::CONTROL_SHADOW);
    ui.painter()
        .add(surface.paint(rect - surface.total_margin()));
    let inner = rect.shrink(t::SPACE_XS);
    let mut panel = child(ui, "controls", inner, inner);
    let output = ScrollArea::vertical()
        .id_salt("mixer-controls")
        .auto_shrink([false, false])
        .show(&mut panel, |ui| {
            let gap = t::SPACE_XS;
            // Compact title and pan rows sit inside the strip's scroll viewport.
            ui.spacing_mut().interact_size.y = t::SPACE_XL;
            ui.spacing_mut().button_padding.y = t::STROKE_WIDTH;
            // Keep each control in the same row for every channel. At very small
            // heights the column can scroll without collapsing a control.
            let rows = t::SPACE_XXXL + t::SPACE_XL * 2.0 + t::BUTTON_HEIGHT + gap * 4.0;
            let height = inner
                .height()
                .max(rows + t::FADER_CAP_HEIGHT + t::SPACE_XXL + t::CAPTION + t::SPACE_SM);
            let (area, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
            let owner = Rect::from_min_size(area.min, vec2(area.width(), t::SPACE_XXXL));
            owner_card(ui, owner, &id, track, f, accent);
            let title = area.with_min_y(area.bottom() - t::SPACE_XL);
            let buttons = title
                .translate(-egui::Vec2::Y * (t::BUTTON_HEIGHT + gap))
                .with_max_y(title.top() - gap);
            let pan = buttons
                .translate(-egui::Vec2::Y * (t::SPACE_XL + gap))
                .with_max_y(buttons.top() - gap);
            let level_rect = area
                .with_min_y(owner.bottom() + gap)
                .with_max_y(pan.top() - gap);
            let mut controls = child(ui, "level controls", level_rect, level_rect);
            let gain_id = format!("{id}.gain");
            let g = controls
                .with_layout(Layout::top_down(Align::Center), |ui| {
                    edits.adjust(ui, &gain_id, gain * 0.5, |ui, value| {
                        kit::channel_level(
                            ui,
                            &id,
                            name,
                            value,
                            accent,
                            level.map(|l| (l.level, l.held)),
                        )
                    })
                })
                .inner;
            if level.is_some_and(|l| l.level.iter().any(|&v| v > 0.0)) {
                ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
            }
            if let Some(g) = g {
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
            if let Some(tr) = track {
                let mut row = child(ui, "pan", pan, pan);
                row.spacing_mut().interact_size.y = t::PAN_THUMB_SIZE;
                row.spacing_mut().slider_rail_height = t::SPACE_XS;
                row.visuals_mut().widgets.inactive.bg_fill = t::GROUND;
                let control = format!("{id}.pan");
                let p = row
                    .with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let prefix =
                            ui.label(RichText::new("Pan").size(t::CAPTION).color(t::TEXT_MUTED));
                        ui.spacing_mut().slider_width =
                            (pan.right() - prefix.rect.right() - t::SPACE_XXXL - gap * 2.0)
                                .max(t::SPACE_XL);
                        let mut signed = tr.mix.pan;
                        let change = edits.adjust(ui, &control, signed, |ui, v| {
                            let r = ui.add(
                                egui::Slider::new(v, -1.0..=1.0)
                                    .show_value(false)
                                    .trailing_fill(false)
                                    .handle_shape(egui::style::HandleShape::Circle),
                            );
                            signed = *v;
                            named(r.accessible_name("Pan"), &control)
                        });
                        let value = if signed.abs() < 0.005 {
                            "C".to_owned()
                        } else {
                            format!(
                                "{}{:.0}",
                                if signed < 0.0 { "L" } else { "R" },
                                signed.abs() * 100.0
                            )
                        };
                        ui.label(RichText::new(value).monospace().size(t::CAPTION));
                        change
                    })
                    .inner;
                if let Some(p) = p {
                    f.handle.user(
                        "Adjust pan",
                        Command::SetMix {
                            track: tr.id,
                            gain: None,
                            pan: Some(p),
                            mute: None,
                            solo: None,
                        },
                    );
                }
                let mut controls = child(ui, "channel switches", buttons, buttons);
                controls.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    if kit::icon_button(
                        ui,
                        &format!("{id}.mute"),
                        &format!("Mute {name}"),
                        Icon::Mute,
                        tr.mix.mute,
                    )
                    .clicked()
                    {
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
                    if kit::icon_button(
                        ui,
                        &format!("{id}.solo"),
                        &format!("Solo {name}"),
                        Icon::Solo,
                        tr.mix.solo,
                    )
                    .clicked()
                    {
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
                    if kit::icon_button(
                        ui,
                        &format!("{id}.arm"),
                        &format!("Arm {name}"),
                        Icon::Arm,
                        armed,
                    )
                    .clicked()
                    {
                        f.handle.user(
                            "Arm recording",
                            Command::Record {
                                track: (!armed).then_some(tr.id),
                            },
                        );
                    }
                });
                let select = ui.put(
                    title,
                    egui::Button::new(RichText::new(name).color(t::GROUND).strong())
                        .corner_radius(t::RADIUS_PILL)
                        .fill(accent),
                );
                selected = named(select, &format!("{id}.select")).clicked();
            } else {
                if let Some(stats) = &engine.stats {
                    ui.put(
                        pan,
                        egui::Label::new(format!("Limiter {:.1} dB", stats.line().limiter_db)),
                    );
                }
                if let Some(s) = &engine.supervisor
                    && named(
                        ui.put(
                            title,
                            egui::Button::new("Reset peaks").corner_radius(t::RADIUS_PILL),
                        ),
                        "mixer.peaks.reset",
                    )
                    .clicked()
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
