//! The selected track's instrument and insert chain, in signal order.

mod modulation;
mod parameters;
mod track;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{
    agent::profile::{Profile, Profiles},
    api::EngineApi,
    conductor::{Handle, View},
    engine::{
        params::Parameters,
        supervisor::{SlotState, StripInfo},
    },
    model::{InsertId, ModTarget, StripRef, Track, TrackId},
    ui::{
        next::{
            devices::{self, Device, Gesture, Place},
            kit,
            state::DragPayload,
            tokens,
        },
        probe,
    },
};
use egui::{Color32, Frame, Response, ScrollArea, Ui};

#[derive(Default)]
pub(in crate::ui::next) struct Devices {
    params: parameters::Panel,
    actions: Actions,
    settings: Option<track::Settings>,
    profiles: ProfileCache,
}

#[derive(Default)]
struct ProfileCache {
    entries: BTreeMap<String, Option<Profile>>,
    refresh: Option<Instant>,
}

impl ProfileCache {
    fn get(&mut self, home: &std::path::Path, plugin: &str, now: Instant) -> Option<&Profile> {
        if self.refresh.is_none_or(|deadline| now >= deadline) {
            self.entries.clear();
            self.refresh = Some(now + Duration::from_secs(2));
        }
        self.entries
            .entry(plugin.to_owned())
            .or_insert_with(|| Profiles::at(home).load(plugin))
            .as_ref()
    }
}

#[derive(Default)]
struct Actions {
    modulation: Option<modulation::Edit>,
    message: Option<String>,
}

struct Chain<'a> {
    handle: &'a Handle,
    engine: &'a EngineApi,
    view: &'a View,
    track: &'a Track,
    slots: &'a [StripInfo],
    color: Color32,
}

impl Chain<'_> {
    fn edit_device(&self, device: &Device, gesture: Gesture) {
        let insert = match device.place {
            Place::Instrument(_) => None,
            Place::Insert(id) => Some(id),
        };
        drop(self.handle.submit_device_edit(
            self.view.epoch(),
            self.track.id,
            insert,
            Some(device.plugin.clone()),
            gesture.transaction(),
        ));
    }
}

fn controls(handle: &Handle, d: &Device) -> Option<Arc<Parameters>> {
    match d.place {
        Place::Instrument(track) => handle.shared().controls(track, &d.plugin),
        Place::Insert(insert) => handle
            .shared()
            .insert_controls(insert)
            .filter(|b| b.plugin == d.plugin),
    }
}

fn prefix(place: Place) -> String {
    match place {
        Place::Instrument(track) => format!("device.{}", track.0),
        Place::Insert(insert) => format!("insert.{}", insert.0),
    }
}

fn identify(response: &Response, id: &str, name: &str) {
    probe::identify(&response.clone().accessible_name(name), id);
}

fn submit(handle: &Handle, gesture: Option<Gesture>) {
    if let Some(gesture) = gesture {
        drop(handle.submit(gesture.transaction()));
    }
}

impl Devices {
    pub(in crate::ui::next) fn finish(&mut self, ui: &Ui, handle: &Handle) {
        self.params.finish(ui, handle);
    }
    pub(in crate::ui::next) fn show(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        engine: &EngineApi,
        id: TrackId,
        view: &View,
    ) {
        let project = &view.session.project;
        let Some(track) = project.track(id) else {
            return;
        };
        let strip = StripRef::Track { track: id };
        let slots = engine
            .supervisor
            .as_ref()
            .map(|s| s.status())
            .unwrap_or_default();
        let chain = Chain {
            handle,
            engine,
            view,
            track,
            slots: &slots,
            color: tokens::TRACKS[usize::from(track.color)].1,
        };
        let devices = devices::chain(project, strip, &engine.registry);
        ui.horizontal_wrapped(|ui| {
            ui.heading(format!("{} devices", track.name));
            track::settings(ui, &chain, &mut self.settings);
            plugin_menu(ui, &chain);
            if kit::button(ui, "modulator.midi", "Modulate MIDI CC").clicked() {
                self.actions.modulation = Some(modulation::Edit::cc(track, &view.session.project));
            }
        });
        if let Some(message) = &self.actions.message {
            ui.label(message);
        }
        ScrollArea::both()
            .id_salt(("device-chain", id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for (i, d) in devices.iter().enumerate() {
                        let profile =
                            self.profiles
                                .get(&engine.data_dir, &d.plugin, Instant::now());
                        let name = prefix(d.place);
                        let frame = Frame::new()
                            .fill(tokens::RAISED)
                            .corner_radius(tokens::RADIUS_MEDIUM)
                            .inner_margin(tokens::SPACE_SM as i8)
                            .shadow(tokens::CONTROL_SHADOW);
                        let card = frame
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(tokens::DEVICE_CARD_WIDTH);
                                    header(ui, &chain, d, &name, i, devices.len());
                                    if let Some(bank) = controls(handle, d) {
                                        self.params.show(
                                            ui,
                                            &chain,
                                            d,
                                            &bank,
                                            profile,
                                            &mut self.actions,
                                        );
                                    }
                                    for (param, m) in &d.modulators {
                                        let bank = controls(handle, d);
                                        let descriptor = bank.as_ref().and_then(|b| b.get(*param));
                                        let label = descriptor.map_or_else(
                                            || format!("Unavailable parameter {param}"),
                                            |p| p.name.clone(),
                                        );
                                        if kit::button(
                                            ui,
                                            &format!("{name}.mod.{param}"),
                                            &format!("{:?} · {label}", m.shape),
                                        )
                                        .clicked()
                                        {
                                            self.actions.modulation =
                                                Some(modulation::Edit::parameter(
                                                    track.id,
                                                    d,
                                                    *param,
                                                    label,
                                                    m.clone(),
                                                ));
                                        }
                                    }
                                })
                            })
                            .response;
                        card.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Group, card.enabled(), &d.name)
                        });
                        identify(&card, &format!("{name}.card"), &d.name);
                        let at = ui
                            .input(|input| input.pointer.hover_pos())
                            .map_or(i, |p| devices::drop_gap(i, p.x, card.rect.center().x));
                        accept_drop(&card, &chain, at);
                    }
                    let end = ui.allocate_response(
                        egui::vec2(tokens::BUTTON_HEIGHT, tokens::CLIP_HEIGHT),
                        egui::Sense::hover(),
                    );
                    ui.painter().text(
                        end.rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "+",
                        egui::FontId::proportional(tokens::HEADING),
                        tokens::TEXT_MUTED,
                    );
                    end.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Group,
                            end.enabled(),
                            "End of device chain",
                        )
                    });
                    identify(&end, "device.chain.end", "End of device chain");
                    accept_drop(&end, &chain, devices.len());
                });
                for m in project.modulators.iter().filter(|m| m.track == id) {
                    let name = match m.target {
                        ModTarget::Cc { controller } => format!("MIDI CC {controller}"),
                        ModTarget::Param { insert, id }
                            if !devices.iter().any(|d| {
                                d.place == insert.map_or(Place::Instrument(track.id), Place::Insert)
                            }) =>
                        {
                            format!(
                                "Unavailable {} parameter {id}",
                                insert.map_or_else(|| "instrument".to_owned(), |i| i.to_string())
                            )
                        }
                        _ => continue,
                    };
                    if kit::button(
                        ui,
                        &format!("modulator.{}", modulation::key(m.target)),
                        &name,
                    )
                    .clicked()
                    {
                        self.actions.modulation = Some(modulation::Edit::saved(
                            track,
                            m.target,
                            name,
                            m.modulator.clone(),
                        ));
                    }
                }
            });
        modulation::show(ui, &chain, &mut self.actions.modulation);
    }
}

fn accept_drop(response: &Response, chain: &Chain<'_>, at: usize) {
    let project = &chain.view.session.project;
    let strip = StripRef::Track {
        track: chain.track.id,
    };
    if egui::DragAndDrop::has_payload_of_type::<InsertId>(&response.ctx)
        && let Some(insert) = response.dnd_release_payload::<InsertId>()
    {
        submit(
            chain.handle,
            devices::move_insert(project, &chain.engine.registry, strip, *insert, at),
        );
    } else if egui::DragAndDrop::has_payload_of_type::<DragPayload>(&response.ctx)
        && let Some(payload) = response.dnd_release_payload::<DragPayload>()
        && let DragPayload::Plugin(key) = &*payload
    {
        submit(
            chain.handle,
            devices::drop_plugin(project, &chain.engine.registry, strip, key, at),
        );
    }
}

fn plugin_menu(ui: &mut Ui, chain: &Chain<'_>) {
    let popup = ui.menu_button("Add device", |ui| {
        ScrollArea::vertical()
            .max_height(ui.ctx().content_rect().height() * 0.6)
            .show(ui, |ui| {
                for entry in chain.engine.registry.list().iter() {
                    let id = format!("device.add.{}", entry.key);
                    let name = format!(
                        "{} · {}",
                        entry.desc.name,
                        crate::engine::registry::format_name(entry.format)
                    );
                    if kit::button(ui, &id, &name).clicked() {
                        submit(
                            chain.handle,
                            devices::drop_on_track(
                                &chain.view.session.project,
                                &chain.engine.registry,
                                chain.track.id,
                                &entry.key,
                            ),
                        );
                        ui.close();
                    }
                }
            });
    });
    identify(&popup.response, "device.add", "Add device");
}

fn header(ui: &mut Ui, chain: &Chain<'_>, d: &Device, name: &str, index: usize, len: usize) {
    let status = chain
        .slots
        .iter()
        .find(|s| s.slot == d.place.slot() && s.plugin == d.plugin);
    ui.horizontal_wrapped(|ui| {
        let title = ui.add(
            egui::Label::new(egui::RichText::new(&d.name).strong())
                .sense(egui::Sense::click_and_drag()),
        );
        identify(&title, &format!("{name}.title"), &d.name);
        if let Place::Insert(insert) = d.place {
            title.dnd_set_drag_payload(insert);
            if kit::pill(ui, &format!("{name}.bypass"), "Bypass", d.bypass).clicked() {
                submit(chain.handle, devices::bypass(&chain.engine.registry, d));
            }
        }
        let menu = ui.menu_button("Options", |ui| {
            let strip = StripRef::Track {
                track: chain.track.id,
            };
            if let Place::Insert(insert) = d.place {
                for (suffix, label, at) in [
                    ("up", "Move earlier", index.saturating_sub(1)),
                    ("down", "Move later", (index + 2).min(len)),
                ] {
                    let gesture = devices::move_insert(
                        &chain.view.session.project,
                        &chain.engine.registry,
                        strip,
                        insert,
                        at,
                    );
                    let button = ui
                        .add_enabled_ui(gesture.is_some(), |ui| {
                            kit::button(ui, &format!("{name}.{suffix}"), label)
                        })
                        .inner;
                    if button.clicked() {
                        submit(chain.handle, gesture);
                        ui.close();
                    }
                }
            }
            if kit::button(ui, &format!("{name}.remove"), "Remove device").clicked() {
                if let Some(gesture) =
                    devices::remove(&chain.view.session.project, &chain.engine.registry, d)
                {
                    chain.edit_device(d, gesture);
                }
                ui.close();
            }
        });
        identify(&menu.response, &format!("{name}.options"), "Device options");
    });
    ui.horizontal_wrapped(|ui| {
        let mut text = match status {
            Some(info) => format!("{:?} · {} frames", info.state, info.latency),
            None if !d.installed => "Plugin not installed".into(),
            None if chain.engine.supervisor.is_none() => "Audio offline".into(),
            None => "Waiting for plugin".into(),
        };
        if let Some(info) = status {
            if info.late {
                text.push_str(" · Late");
            }
            if let Some(why) = &info.message {
                text.push_str(" · ");
                text.push_str(why);
            }
        }
        let status_label = ui.small(&text);
        identify(&status_label, &format!("{name}.status"), &text);
        if let (Some(sup), Some(info)) = (&chain.engine.supervisor, status) {
            if info.state == SlotState::Running && d.has_editor {
                let open = !info.editor;
                if kit::button(
                    ui,
                    &format!("{name}.editor"),
                    if open { "Open editor" } else { "Close editor" },
                )
                .clicked()
                {
                    let sup = sup.clone();
                    let epoch = chain.view.epoch();
                    let device = info.clone();
                    std::thread::spawn(move || {
                        if let Err(why) = sup.slot_editor_for(device, epoch, open) {
                            log::warn!("device editor: {why}");
                        }
                    });
                }
            } else if matches!(info.state, SlotState::Failed | SlotState::Crashed)
                && kit::button(ui, &format!("{name}.reload"), "Reload").clicked()
            {
                let sup = sup.clone();
                let epoch = chain.view.epoch();
                let device = info.clone();
                std::thread::spawn(move || {
                    if let Err(why) = sup.slot_reload_for(device, epoch) {
                        log::warn!("device reload: {why}");
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_profile_written_after_the_chain_opens_reaches_the_cache() {
        let home = std::env::temp_dir().join(format!("km-v4-profile-{}", std::process::id()));
        let mut cache = ProfileCache::default();
        let now = Instant::now();
        assert!(cache.get(&home, "clap:gain", now).is_none());
        let profile = Profile {
            plugin: "clap:gain".into(),
            name: "Gain".into(),
            summary: "Level".into(),
            groups: vec![],
        };
        Profiles::at(&home).save_new(&profile).unwrap();
        assert!(cache.get(&home, "clap:gain", now).is_none());
        assert_eq!(
            cache.get(&home, "clap:gain", now + Duration::from_secs(2)),
            Some(&profile)
        );
        std::fs::remove_dir_all(home).unwrap();
    }
}
