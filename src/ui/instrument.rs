use std::sync::Arc;

use egui::{ComboBox, Key, ScrollArea, TextEdit, Ui};
use km_ipc::wire::ParamInfo;

use super::widgets::{self, ParamMode};
use crate::api::EngineApi;
use crate::command::Command;
use crate::conductor::Handle;
use crate::engine::params::Parameters;
use crate::engine::supervisor::{SlotKey, SlotState};
use crate::model::{Instrument, LockTarget, Track, TrackId};

struct Drag {
    track: TrackId,
    plugin: String,
    id: u32,
    name: String,
    before: f64,
    position: f32,
    value: f64,
}

#[derive(Default)]
pub(crate) struct Panel {
    filter: String,
    bank: Option<Arc<Parameters>>,
    visible: Vec<usize>,
    drag: Option<Drag>,
}

pub(crate) fn plain_value(p: &ParamInfo, knob: f32) -> f64 {
    let mut at = f64::from(knob.clamp(0.0, 1.0));
    if p.steps > 0 {
        let steps = f64::from(p.steps);
        at = (at * steps).round() / steps;
    }
    (p.min + at * (p.max - p.min)).clamp(p.min, p.max)
}

impl Panel {
    pub fn show(&mut self, ui: &mut Ui, track: &Track, engine: &EngineApi, handle: &Handle) {
        widgets::section_header(ui, "INSTRUMENT");
        let entries = engine.registry.list();
        let key = track.instrument.as_ref().map(|i| i.plugin.as_str());
        let selected = entries.iter().find(|e| Some(e.key.as_str()) == key);
        let name = selected
            .map(|e| e.desc.name.as_str())
            .or(key)
            .unwrap_or("None");
        ComboBox::from_id_salt(("instrument", track.id))
            .width(ui.available_width())
            .selected_text(name)
            .show_ui(ui, |ui| {
                let mut choice = key;
                ui.selectable_value(&mut choice, None, "None");
                for entry in entries.iter().filter(|e| e.desc.is_instrument) {
                    ui.selectable_value(&mut choice, Some(entry.key.as_str()), &entry.desc.name);
                }
                if choice != key {
                    handle.user(
                        "Set instrument",
                        Command::SetInstrument {
                            track: track.id,
                            plugin: choice.map(str::to_owned),
                        },
                    );
                }
            });
        let Some(slot) = &track.instrument else {
            return;
        };
        let Some(supervisor) = &engine.supervisor else {
            ui.label("Audio offline");
            return;
        };
        let status = supervisor.status();
        let Some(s) = status
            .iter()
            .find(|s| s.slot == SlotKey::Instrument { track: track.id } && s.plugin == slot.plugin)
        else {
            ui.label("Loading…");
            return;
        };
        let id = track.id;
        match s.state {
            SlotState::Loading => {
                ui.label("Loading…");
            }
            SlotState::Crashed | SlotState::Failed => {
                ui.label(s.message.as_deref().unwrap_or("Instrument unavailable"));
                if ui.button("Reload").clicked() {
                    let sup = supervisor.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = sup.reload(id) {
                            log::warn!("instrument: {e}");
                        }
                    });
                }
            }
            SlotState::Running => {
                ui.horizontal(|ui| {
                    if s.late {
                        ui.label("Late");
                    }
                    if selected.is_some_and(|e| e.desc.has_editor) {
                        let open = !s.editor;
                        if ui
                            .button(if open { "Open editor" } else { "Close editor" })
                            .clicked()
                        {
                            let sup = supervisor.clone();
                            std::thread::spawn(move || {
                                if let Err(e) = sup.editor(id, open) {
                                    log::warn!("editor: {e}");
                                }
                            });
                        }
                    }
                });
                if let Some(bank) = handle.shared().controls(id, &slot.plugin) {
                    self.knobs(ui, id, slot, bank, handle);
                }
            }
        }
    }

    fn knobs(
        &mut self,
        ui: &mut Ui,
        track: TrackId,
        slot: &Instrument,
        bank: Arc<Parameters>,
        handle: &Handle,
    ) {
        if bank.info.is_empty() {
            ui.label("No parameters.");
            return;
        }
        let switched = self
            .bank
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &bank));
        if switched {
            self.bank = Some(bank.clone());
        }
        let changed = ui
            .add(TextEdit::singleline(&mut self.filter).hint_text("Find parameter"))
            .changed();
        if switched || changed {
            let query = self.filter.to_lowercase();
            self.visible = bank
                .info
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    (query.is_empty()
                        || p.name.to_lowercase().contains(&query)
                        || p.group.to_lowercase().contains(&query))
                    .then_some(i)
                })
                .collect();
        }
        let cols = ((ui.available_width() / 74.0) as usize).max(1);
        let rows = self.visible.len().div_ceil(cols);
        let view = handle.view();
        if rows == 0 {
            ui.label("No matching parameters.");
            return;
        }
        ScrollArea::vertical()
            .id_salt(("knobs", track))
            .max_height(225.0)
            .show_rows(ui, 74.0, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        for &i in self.visible.iter().skip(row * cols).take(cols) {
                            let p = &bank.info[i];
                            let active = self.drag.as_ref().filter(|d| {
                                d.track == track && d.plugin == slot.plugin && d.id == p.id
                            });
                            let before = active.map_or_else(|| bank.value(i), |d| d.before);
                            let mut norm = active.map_or_else(
                                || ((before - p.min) / (p.max - p.min)) as f32,
                                |d| d.position,
                            );
                            let label: String = p.name.chars().take(11).collect();
                            ui.push_id(p.id, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(64.0);
                                    let target = LockTarget::Param { track, id: p.id };
                                    let locked = view.session.project.is_locked(target);
                                    let mode = if locked {
                                        ParamMode::UserOwned
                                    } else {
                                        ParamMode::Free
                                    };
                                    let (changed, toggle) =
                                        widgets::knob(ui, &label, &mut norm, mode, 47.0);
                                    if toggle {
                                        let cmd = if locked {
                                            Command::Unlock { target }
                                        } else {
                                            Command::Lock { target }
                                        };
                                        handle.user(
                                            if locked {
                                                "Unlock parameter"
                                            } else {
                                                "Lock parameter"
                                            },
                                            cmd,
                                        );
                                    }
                                    if changed {
                                        let value = plain_value(p, norm);
                                        bank.preview(p.id, value);
                                        self.drag = Some(Drag {
                                            track,
                                            plugin: slot.plugin.clone(),
                                            id: p.id,
                                            name: p.name.clone(),
                                            before,
                                            position: norm,
                                            value,
                                        });
                                    }
                                    ui.small(format!("{:.3} {}", plain_value(p, norm), p.unit));
                                })
                                .response
                                .on_hover_text(format!(
                                    "{}\n{}\nCtrl+click to toggle the parameter lock",
                                    p.group, p.name
                                ));
                            });
                        }
                    });
                }
            });
    }

    pub fn finish_drag(&mut self, ui: &Ui, handle: &Handle) {
        let held = ui.input(|i| {
            i.pointer.primary_down()
                || [Key::ArrowLeft, Key::ArrowRight, Key::A, Key::D]
                    .iter()
                    .any(|k| i.key_down(*k))
        });
        if !held
            && let Some(d) = self.drag.take()
            && d.before != d.value
        {
            handle.user_edit(
                &format!("Set {}", d.name),
                Command::SetParam {
                    track: d.track,
                    plugin: d.plugin,
                    id: d.id,
                    value: d.value,
                },
                Some(d.before),
            );
        }
    }
}
