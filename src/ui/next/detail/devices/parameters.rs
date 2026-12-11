use super::{Actions, Chain, Device, Place, identify, kit, modulation, prefix, tokens};
use crate::ui::next::kit::icon::Icon;
use crate::{
    agent::profile::Profile,
    command::{Author, Command},
    conductor::Handle,
    engine::{params::Parameters, supervisor::SlotKey},
    midi::router::LearnTarget,
    model::{LockTarget, ParamTarget, Project},
    ui::{instrument::plain_value, next::devices::first_params},
};
use egui::{Key, Ui};
use km_ipc::wire::ParamInfo;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(super) struct Panel {
    lists: BTreeMap<SlotKey, ParamList>,
    drag: Option<Drag>,
}

#[derive(Default)]
struct ParamList {
    bank: std::sync::Weak<Parameters>,
    filter: String,
    all: bool,
    visible: Arc<[u32]>,
}

struct Drag {
    slot: SlotKey,
    plugin: String,
    bank: Arc<Parameters>,
    id: u32,
    name: String,
    before: f64,
    value: f64,
    position: f32,
}

fn configured(project: &Project, place: Place, plugin: &str, id: u32) -> Option<f64> {
    match place {
        Place::Instrument(track) => {
            let instr = project.track(track)?.instrument.as_ref()?;
            (instr.plugin == plugin)
                .then(|| instr.params.get(&id).copied())
                .flatten()
        }
        Place::Insert(insert) => {
            let (_, _, effect) = project.insert(insert)?;
            (effect.plugin == plugin)
                .then(|| effect.params.get(&id).copied())
                .flatten()
        }
    }
}

/// A lock at the top right of a knob's dial: agents leave this parameter alone.
fn locked(ui: &mut Ui, knob: &egui::Response, name: &str) {
    let dial = knob.rect.bottom() - tokens::CAPTION - tokens::SPACE_XS - tokens::KNOB_SIZE * 0.5;
    let center = egui::pos2(
        knob.rect.center().x + tokens::KNOB_SIZE * 0.5 - tokens::SPACE_XS,
        dial - tokens::KNOB_SIZE * 0.5 + tokens::SPACE_XS,
    );
    ui.painter()
        .circle_filled(center, tokens::ICON_SIZE * 0.5, tokens::CONTROL);
    let mark = ui.put(
        egui::Rect::from_center_size(center, egui::Vec2::splat(tokens::ICON_SIZE)),
        egui::Label::new(Icon::Lock.text().size(tokens::CAPTION).color(tokens::TEXT)),
    );
    identify(&mark, &format!("{name}.locked"), "Locked for agents");
}

/// Four knob columns fill a device card.
fn column(ui: &Ui) -> f32 {
    (tokens::DEVICE_CARD_WIDTH - ui.spacing().item_spacing.x * 3.0) / 4.0
}

fn norm(p: &ParamInfo, v: f64) -> f32 {
    if p.max <= p.min {
        0.0
    } else {
        ((v - p.min) / (p.max - p.min)).clamp(0.0, 1.0) as f32
    }
}

impl Panel {
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        chain: &Chain<'_>,
        device: &Device,
        bank: &Arc<Parameters>,
        profile: Option<&Profile>,
        actions: &mut Actions,
    ) {
        let slot = device.place.slot();
        let base = prefix(device.place);
        let list = self.lists.entry(slot).or_default();
        if bank.info.is_empty() {
            ui.label("No parameters");
            return;
        }
        let mut changed = !std::sync::Weak::ptr_eq(&list.bank, &Arc::downgrade(bank));
        if list.all {
            let field = ui.add(
                egui::TextEdit::singleline(&mut list.filter).hint_text("Find parameter or group"),
            );
            identify(&field, &format!("{base}.search"), "Find parameter or group");
            changed |= field.changed();
        }
        if changed {
            list.bank = Arc::downgrade(bank);
            list.visible = if list.all {
                let query = list.filter.trim().to_lowercase();
                bank.info
                    .iter()
                    .filter(|p| {
                        query.is_empty()
                            || p.name.to_lowercase().contains(&query)
                            || p.group.to_lowercase().contains(&query)
                    })
                    .map(|p| p.id)
                    .collect()
            } else {
                first_params(profile, &bank.info).into()
            };
        }
        let ids = list.visible.clone();
        if ids.is_empty() {
            ui.label("No matching parameters");
        }
        // Four knobs per row in fixed columns, with the full plugin list virtualized.
        let column = column(ui);
        let grid = egui::ScrollArea::vertical()
            .id_salt((&base, "params"))
            .max_height(ui.available_height())
            .show_rows(
                ui,
                tokens::PARAM_ROW_HEIGHT,
                ids.len().div_ceil(4),
                |ui, rows| {
                    for row in rows {
                        ui.horizontal(|ui| {
                            for &id in ids.iter().skip(row * 4).take(4) {
                                let p = bank.get(id).expect("reported parameter");
                                ui.allocate_ui_with_layout(
                                    egui::vec2(column, tokens::PARAM_ROW_HEIGHT),
                                    egui::Layout::top_down(egui::Align::Center),
                                    |ui| self.parameter(ui, chain, device, bank, p, actions),
                                );
                            }
                        });
                    }
                },
            );
        let viewport = ui.interact(
            grid.inner_rect.intersect(ui.clip_rect()),
            grid.id.with("viewport"),
            egui::Sense::hover(),
        );
        viewport.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::ScrollView, true, "Parameter grid")
        });
        crate::ui::probe::identify(&viewport, &format!("{base}.parameters.viewport"));
    }

    /// The width of the knob columns the device showed last, at most four.
    pub(super) fn grid_width(&self, ui: &Ui, device: &Device) -> f32 {
        let gap = ui.spacing().item_spacing.x;
        let columns = self
            .lists
            .get(&device.place.slot())
            .map_or(4, |l| l.visible.len().clamp(1, 4)) as f32;
        columns * column(ui) + (columns - 1.0) * gap
    }

    /// Show every parameter with a search field, or the profile's first ones.
    pub(super) fn all_button(&mut self, ui: &mut Ui, device: &Device) {
        let list = self.lists.entry(device.place.slot()).or_default();
        if kit::icon_button(
            ui,
            &format!("{}.parameters", prefix(device.place)),
            "All parameters",
            Icon::Effect,
            list.all,
        )
        .clicked()
        {
            list.all = !list.all;
            list.bank = std::sync::Weak::new();
        }
    }

    fn parameter(
        &mut self,
        ui: &mut Ui,
        chain: &Chain<'_>,
        device: &Device,
        bank: &Arc<Parameters>,
        p: &ParamInfo,
        actions: &mut Actions,
    ) {
        let name = format!("{}.param.{}", prefix(device.place), p.id);
        let held = self.drag.as_ref().filter(|d| {
            d.slot == device.place.slot() && d.id == p.id && Arc::ptr_eq(&d.bank, bank)
        });
        let current = bank.current(p.id).unwrap_or(p.value);
        let mut position = held.map_or_else(|| norm(p, current), |d| d.position);
        let before = held.map_or(current, |d| d.before);
        let modulator = device
            .modulators
            .iter()
            .find(|(id, _)| *id == p.id)
            .map(|(_, m)| m);
        let prepared = chain.view.upcoming.as_ref().filter(|up| {
            up.authors.iter().any(|a| matches!(a, Author::Agent(_)))
                && configured(&up.project, device.place, &device.plugin, p.id).is_some_and(|next| {
                    Some(next)
                        != configured(
                            chain.view.project_at(chain.handle.clock().1),
                            device.place,
                            &device.plugin,
                            p.id,
                        )
                })
        });
        let value = format!("{:.3} {}", plain_value(p, position), p.unit)
            .trim_end()
            .to_owned();
        let caption = kit::KnobFace {
            readout: Some(&value),
            hover_keys: true,
            modulation: modulator.map(|m| (norm(p, m.min), norm(p, m.max))),
            upcoming: prepared.is_some(),
            step: (p.steps > 0).then(|| 1.0 / p.steps as f32),
        };
        let response = ui
            .add_enabled_ui(p.max > p.min, |ui| {
                kit::parameter_knob(ui, &name, &p.name, &mut position, chain.color, caption)
            })
            .inner;
        if response.changed() && (self.drag.is_none() || held.is_some()) {
            let value = plain_value(p, position);
            if bank.preview(p.id, value) {
                self.drag = Some(Drag {
                    slot: device.place.slot(),
                    plugin: device.plugin.clone(),
                    bank: bank.clone(),
                    id: p.id,
                    name: p.name.clone(),
                    before,
                    value,
                    position,
                });
            }
        }
        let target = ParamTarget {
            insert: match device.place {
                Place::Instrument(_) => None,
                Place::Insert(id) => Some(id),
            },
            id: p.id,
        };
        let lock = LockTarget::Param {
            track: chain.track.id,
            id: p.id,
        };
        if target.insert.is_none() && chain.view.session.project.is_locked(lock) {
            locked(ui, &response, &name);
        }
        let toggle_lock = || {
            let cmd = if chain.view.session.project.is_locked(lock) {
                Command::Unlock { target: lock }
            } else {
                Command::Lock { target: lock }
            };
            chain.edit_device(
                device,
                super::Gesture {
                    label: "Change parameter lock".into(),
                    cmds: vec![cmd],
                },
            );
        };
        if target.insert.is_none() && response.clicked() && ui.input(|i| i.modifiers.command) {
            toggle_lock();
        }
        response.context_menu(|ui| {
            if target.insert.is_none() {
                let locked = chain.view.session.project.is_locked(lock);
                if kit::pill(ui, &format!("{name}.lock"), "Lock for agents", locked).clicked() {
                    toggle_lock();
                    ui.close();
                }
            }
            if p.automatable && kit::button(ui, &format!("{name}.modulate"), "Modulation").clicked()
            {
                actions.modulation = Some(modulation::Edit::parameter(
                    chain.track.id,
                    device,
                    p.id,
                    p.name.clone(),
                    modulator
                        .cloned()
                        .unwrap_or_else(|| crate::ui::next::devices::parameter_range(p, current)),
                ));
                ui.close();
            }
            for (id, label, on) in [
                ("learn", "Learn MIDI controller", true),
                ("cancel", "Cancel MIDI learn", false),
            ] {
                if kit::button(ui, &format!("{name}.{id}"), label).clicked() {
                    actions.message = Some(
                        match if on {
                            LearnTarget::capture(
                                &chain.view.session.project,
                                chain.track.id,
                                target,
                            )
                            .ok_or_else(|| "The parameter device is unavailable".to_owned())
                            .and_then(|target| chain.handle.learn_controller(Some(target)))
                        } else {
                            chain.handle.learn_controller(None)
                        } {
                            Ok(()) if on => format!("MIDI learn armed for {}", p.name),
                            Ok(()) => "MIDI learn cancelled".into(),
                            Err(e) => e,
                        },
                    );
                    ui.close();
                }
            }
        });
        let mut hint = format!("{} · {value}", p.name);
        if !p.group.is_empty() {
            hint.push_str(&format!(" · {}", p.group));
        }
        if let Some(m) = modulator {
            hint.push_str(&format!(" · {:?} {:.3}–{:.3}", m.shape, m.min, m.max));
        }
        if let Some(up) = prepared {
            let authors = up
                .authors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            hint.push_str(&format!(
                " · {authors}, bar {}",
                up.landing_bar / u64::from(chain.view.session.project.tempo.bar_ticks()) + 1
            ));
        }
        response.on_hover_text(hint);
    }

    pub(in crate::ui::next) fn finish(&mut self, ui: &Ui, handle: &Handle) {
        let held = ui.input(|i| {
            i.pointer.primary_down()
                || [
                    Key::ArrowLeft,
                    Key::ArrowRight,
                    Key::ArrowUp,
                    Key::ArrowDown,
                    Key::A,
                    Key::D,
                ]
                .into_iter()
                .any(|key| i.key_down(key))
        });
        if held {
            return;
        }
        let Some(d) = self.drag.take() else {
            return;
        };
        let (live, cmd) = match d.slot {
            SlotKey::Instrument { track } => (
                handle.shared().controls(track, &d.plugin),
                Command::SetParam {
                    track,
                    plugin: d.plugin.clone(),
                    id: d.id,
                    value: d.value,
                },
            ),
            SlotKey::Insert { insert } => (
                handle.shared().insert_controls(insert),
                Command::SetInsertParam {
                    insert,
                    id: d.id,
                    value: d.value,
                },
            ),
        };
        if d.value != d.before && live.is_some_and(|b| Arc::ptr_eq(&b, &d.bank)) {
            handle.user_edit(&format!("Set {}", d.name), cmd, Some(d.before));
        }
    }
}
