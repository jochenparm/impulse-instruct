//! Audio tracks share the same source and monitoring controls on both pages.
use super::{
    kit::{self, icon::Icon},
    tokens as t,
};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    model::{AudioInput, InputMonitor, Track},
    ui::probe,
};
use egui::{Align2, FontId, PointerButton, Rect, Sense, Ui, pos2, vec2};
use std::sync::Arc;

fn mode(m: InputMonitor) -> &'static str {
    match m {
        InputMonitor::In => "In",
        InputMonitor::Auto => "Auto",
        InputMonitor::Off => "Off",
    }
}

pub(super) fn choose(ui: &Ui, base: &str) {
    ui.data_mut(|d| d.insert_temp(egui::Id::unique(("choose input", base)), true));
    ui.ctx().request_repaint();
}

pub(super) fn button(
    ui: &mut Ui,
    rect: Rect,
    base: &str,
    handle: &Handle,
    view: &View,
    track: &Arc<Track>,
) {
    let inputs = &handle.shared().inputs;
    let id = track.id;
    let perf = &view.session.perf;
    let current = perf.arming.audio.get(&id);
    let status = current.and_then(|s| inputs.status(track, s));
    let error = status.as_ref().and_then(|s| s.error());
    let listening =
        error.is_none() && status.is_some() && current.is_some_and(|s| s.monitored(perf.armed(id)));
    let level = status.as_ref().map_or(0., |s| s.level());
    let text = if let Some(s) = current {
        let ch = s.channel;
        let channels = if s.stereo {
            format!("{ch}–{}", ch.saturating_add(1))
        } else {
            ch.to_string()
        };
        format!("In {channels} · {}", mode(s.monitor))
    } else {
        "Choose input".to_string()
    };
    let key = format!("{base}.input");
    let owner = (view.epoch(), Arc::as_ptr(&track.allocation) as usize);
    let button = ui
        .interact(rect, ui.make_persistent_id((&key, owner)), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &text));
    probe::identify(&button, &key);
    let p = ui.painter_at(rect);
    if button.hovered() || button.has_focus() {
        p.rect_filled(rect, t::RADIUS_SMALL, t::CONTROL);
    }
    let ink = if error.is_some() {
        t::METER_CLIP
    } else if listening {
        t::METER_SAFE
    } else {
        t::TEXT_MUTED
    };
    let icon = Icon::Sound.text().color(ink).size(t::BODY);
    let glyph = egui::WidgetText::from(icon).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    p.galley(
        rect.left_center() - egui::Vec2::Y * glyph.size().y * 0.5,
        glyph,
        ink,
    );
    p.text(
        rect.left_center() + egui::Vec2::X * t::SPACE_LG,
        Align2::LEFT_CENTER,
        &text,
        FontId::proportional(t::CAPTION),
        ink,
    );
    let meter = Rect::from_center_size(
        rect.right_center() - egui::Vec2::X * t::SPACE_LG,
        vec2(t::SPACE_XL, t::SPACE_XS),
    );
    if status.is_some() {
        p.rect_filled(meter, t::RADIUS_MARKER, t::GROUND);
        let width = (crate::audio::lin_to_db(level) / 60. + 1.).clamp(0., 1.);
        p.rect_filled(
            meter.with_max_x(meter.left() + meter.width() * width),
            t::RADIUS_MARKER,
            t::METER_SAFE,
        );
        ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
    }
    if listening || error.is_some() {
        p.circle_filled(
            pos2(meter.left() - t::SPACE_SM, rect.center().y),
            t::SPACE_XS,
            ink,
        );
    }
    let destination = crate::library::Destination::new(track);
    let target = (view.epoch(), destination.clone(), current.cloned());
    let clicked = kit::press_target(&button, target.clone(), PointerButton::Primary).is_some()
        && button.clicked();
    let choose = ui
        .data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(("choose input", base))))
        .unwrap_or_default();
    if clicked || choose {
        inputs.refresh();
    }
    let mut next = current.cloned();
    let popup = egui::Popup::from_response(&button)
        .open_memory(if choose {
            Some(egui::SetOpenCommand::Bool(true))
        } else {
            clicked.then_some(egui::SetOpenCommand::Toggle)
        })
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    if let Some(s) = current {
        button.clone().on_hover_text(error.unwrap_or(&s.device));
    }
    popup.show(|ui| {
        ui.set_width(t::BROWSER_WIDTH);
        ui.horizontal(|ui| {
            ui.strong("Audio input");
            if kit::icon_action(
                ui,
                &format!("{key}.refresh"),
                "Refresh inputs",
                Icon::Refresh,
            )
            .clicked()
            {
                inputs.refresh();
            }
            if kit::clicked_on(
                &kit::button(ui, &format!("{key}.clear"), "Disconnect"),
                target.clone(),
            ) {
                next = None;
                ui.close();
            }
        });
        if !inputs.running() {
            ui.label("Start audio to use an input");
            return;
        }
        if let Some(error) = error {
            ui.colored_label(t::METER_CLIP, error);
        }
        if let Some(s) = &mut next {
            ui.label(&s.device);
            ui.horizontal(|ui| {
                ui.label("Channel");
                // Keep both a text edit and a held drag with the input that began it.
                ui.push_id((owner, current), |ui| {
                    let draft = ui.scope_id().with("channel");
                    let mut value = ui
                        .data_mut(|d| d.remove_temp::<u16>(draft))
                        .unwrap_or(s.channel);
                    let upper = if s.stereo { u16::MAX - 1 } else { u16::MAX };
                    let channel = ui.add(
                        egui::DragValue::new(&mut value)
                            .range(1..=upper)
                            .update_while_editing(false),
                    );
                    probe::identify(&channel, &format!("{key}.channel"));
                    if channel.dragged() {
                        ui.data_mut(|d| d.insert_temp(draft, value));
                    } else if channel.changed() || channel.drag_stopped() {
                        s.channel = value;
                    }
                });
                for stereo in [false, true] {
                    let label = if stereo { "Stereo" } else { "Mono" };
                    if kit::clicked_on(
                        &ui.add_enabled_ui(!stereo || s.channel < u16::MAX, |ui| {
                            kit::pill(ui, &format!("{key}.{label}"), label, s.stereo == stereo)
                        })
                        .inner,
                        target.clone(),
                    ) {
                        s.stereo = stereo;
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Monitor");
                for setting in [InputMonitor::In, InputMonitor::Auto, InputMonitor::Off] {
                    let label = mode(setting);
                    if kit::clicked_on(
                        &kit::pill(ui, &format!("{key}.{label}"), label, s.monitor == setting),
                        target.clone(),
                    ) {
                        s.monitor = setting;
                    }
                }
            });
            if let Some(status) = &status {
                ui.horizontal(|ui| {
                    kit::meter_with_length(
                        ui,
                        &format!("{key}.level"),
                        "Audio input level",
                        egui::Direction::LeftToRight,
                        level,
                        t::METER_LENGTH,
                    );
                    ui.label(format!(
                        "{:.1} dB · {:.1} ms input",
                        crate::audio::lin_to_db(level),
                        status.latency().as_secs_f64() * 1000.
                    ));
                });
            } else {
                ui.weak("Auto monitors while armed. Off records without monitoring.");
            }
        }
        ui.separator();
        ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
        let devices = inputs.devices();
        let filter = button.id.with("filter");
        let mut query = ui
            .data_mut(|d| d.remove_temp::<String>(filter))
            .unwrap_or_default();
        let search = ui.add(egui::TextEdit::singleline(&mut query).hint_text("Find input"));
        probe::identify(&search, &format!("{key}.search"));
        let lower = query.to_lowercase();
        ui.data_mut(|d| d.insert_temp(filter, query));
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(t::METER_LENGTH)
            .show(ui, |ui| {
                for d in devices.iter().filter(|d| {
                    lower.is_empty()
                        || d.name.to_lowercase().contains(&lower)
                        || d.id.to_lowercase().contains(&lower)
                }) {
                    let chosen = current.is_some_and(|s| s.device == d.id);
                    let r = ui
                        .add(egui::Button::new(&d.name).selected(chosen).truncate())
                        .on_hover_text(&d.id);
                    if ui.clip_rect().contains(r.rect.center()) {
                        probe::identify(&r, &format!("{key}.device.{}", d.id));
                    }
                    if kit::clicked_on(&r, (target.clone(), d.id.clone())) && !chosen {
                        next = Some(AudioInput {
                            device: d.id.clone(),
                            channel: 1,
                            stereo: false,
                            monitor: InputMonitor::Auto,
                        });
                    }
                }
            });
    });
    if next != current.cloned() {
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: "Set audio input".into(),
            cmds: vec![Command::SetAudioInput {
                track: id,
                input: next,
            }],
        };
        let observed = current.cloned();
        handle.submit_session_checked(view.epoch(), tx, "Audio input changed", move |session| {
            destination.matches(&session.project)
                && session.perf.arming.audio.get(&id) == observed.as_ref()
        });
    }
}
