//! Studio clock, monitor assignments and named hardware controls.
mod chart;
mod controls;

use std::collections::BTreeMap;

use crate::conductor::Handle;
use crate::midi::{device, studio};
use crate::ui::{
    next::{kit, tokens},
    probe,
};
use egui::{ComboBox, Ui};

#[derive(Default)]
pub struct Devices {
    profiles: BTreeMap<String, controls::Panel>,
    selected: String,
    monitor_port: Option<String>,
    message: String,
    loaded: bool,
    chart: chart::Chart,
}

// A MIDI rescan can move a different port under a pending click. Keep the
// visible order until the popup closes and retire vanished rows in place.
#[derive(Clone, Default)]
struct OpenPicker {
    frame: u64,
    rows: Vec<Choice>,
}

#[derive(Clone)]
struct Choice {
    key: String,
    name: String,
    available: bool,
}

fn picker<'a>(
    ui: &mut Ui,
    label: &str,
    id: &str,
    selected: &mut Option<String>,
    choices: impl Iterator<Item = (String, &'a str)>,
) {
    let popup = ui.make_persistent_id((id, "choices"));
    let frame = ui.ctx().cumulative_frame_nr();
    let previous = ui.data_mut(|d| d.remove_temp::<OpenPicker>(popup));
    let pick = ComboBox::from_label(label)
        .selected_text(selected.as_deref().unwrap_or("Off"))
        .show_ui(ui, |ui| {
            let off = ui.selectable_value(selected, None, "Off");
            probe::identify(&off, &format!("{id}.off"));
            let rows = if let Some(mut old) = previous.filter(|old| frame <= old.frame + 1) {
                let live: BTreeMap<_, _> = choices.collect();
                for row in &mut old.rows {
                    row.available &= live.get(&row.key).copied() == Some(row.name.as_str());
                }
                old.rows
            } else {
                choices
                    .map(|(key, name)| Choice {
                        key,
                        name: name.into(),
                        available: true,
                    })
                    .collect()
            };
            for choice in &rows {
                let chosen = selected.as_ref() == Some(&choice.name);
                let mut row = ui.add_enabled(
                    choice.available,
                    egui::Button::selectable(chosen, &choice.name),
                );
                if row.clicked() && !chosen {
                    *selected = Some(choice.name.clone());
                    row.mark_changed();
                }
                probe::identify(&row, &format!("{id}.choice.{}", choice.key));
            }
            let viewport = ui.interact(
                ui.min_rect().intersect(ui.clip_rect()),
                ui.make_persistent_id("choices-viewport"),
                egui::Sense::hover(),
            );
            viewport.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ScrollView, true, label));
            probe::identify(&viewport, &format!("{id}.choices"));
            OpenPicker { frame, rows }
        });
    if let Some(rows) = pick.inner
        && ComboBox::is_open(ui.ctx(), pick.response.id)
    {
        ui.data_mut(|d| d.insert_temp(popup, rows));
    }
    probe::identify(&pick.response, id);
}

fn port_choice(port: &crate::midi::router::PortInfo) -> (String, &str) {
    (format!("{}.{}", port.client, port.port), &port.name)
}

impl Devices {
    pub(super) fn clock(&mut self, ui: &mut Ui, handle: &Handle) {
        let shared = handle.shared();
        let ports = &shared.routing().ports;
        let inputs = || ports.iter().filter(|p| p.input).map(port_choice);
        let outputs = || ports.iter().filter(|p| p.output).map(port_choice);
        let studio = shared.studio();
        let mut clock = studio.clock.clone();
        ui.heading("MIDI clock");
        picker(
            ui,
            "Follow clock from",
            "studio.clock.input",
            &mut clock.input,
            inputs(),
        );
        picker(
            ui,
            "Send clock to",
            "studio.clock.output",
            &mut clock.output,
            outputs(),
        );
        if clock != studio.clock {
            self.message = studio::update_settings(shared, None, Some(clock))
                .err()
                .unwrap_or_default();
        }
        ui.separator();
        picker(
            ui,
            "Monitor port",
            "studio.monitor.port",
            &mut self.monitor_port,
            ports.iter().map(port_choice),
        );
        if let Some(port) = &self.monitor_port {
            let previous = studio.profiles.get(port).cloned();
            let mut selected = previous.clone();
            picker(
                ui,
                "Monitor profile",
                "studio.monitor.profile",
                &mut selected,
                self.profiles
                    .keys()
                    .map(|name| (name.clone(), name.as_str())),
            );
            if previous != selected {
                self.message = studio::edit_if(
                    shared,
                    |s| s.profiles.get(port) == previous.as_ref(),
                    |studio| {
                        if let Some(id) = selected {
                            studio.profiles.insert(port.clone(), id);
                        } else {
                            studio.profiles.remove(port);
                        }
                    },
                )
                .err()
                .unwrap_or_default();
            }
        }
    }

    pub(super) fn add_profile(&mut self, ui: &mut Ui) {
        self.chart.button(ui);
    }

    pub(super) fn parameters(&mut self, ui: &mut Ui, handle: &Handle, model: Option<&str>) {
        let shared = handle.shared();
        let created = self.chart.show(ui, model);
        let mut refresh = matches!(created, Some(Ok(_)));
        ui.horizontal_wrapped(|ui| {
            ui.heading("Hardware profiles");
            refresh |= kit::button(ui, "studio.profiles.reload", "Reload profiles").clicked();
            if self.chart.busy() {
                ui.spinner();
                ui.label("Reading MIDI chart…");
            }
        });
        if !self.loaded || refresh {
            self.loaded = true;
            let dir = device::profile_dir();
            match device::list_profiles(&dir) {
                Ok(ids) => {
                    self.message = match &created {
                        Some(Ok(id)) => {
                            format!("Added {id}. Review the profile against the manual.")
                        }
                        _ => String::new(),
                    };
                    self.profiles = ids
                        .into_iter()
                        .map(|id| {
                            let profile = device::load_profile(&dir, &id);
                            let panel = controls::Panel::load(profile, self.profiles.remove(&id));
                            (id, panel)
                        })
                        .collect();
                    if !self.profiles.contains_key(&self.selected) {
                        self.selected = self.profiles.keys().next().cloned().unwrap_or_default();
                    }
                }
                Err(why) => self.message = why,
            }
            if refresh {
                studio::reload_profiles(shared);
            }
        }
        if let Some(Err(why)) = created {
            self.message = why;
        }
        if self.profiles.is_empty() {
            ui.weak("Use + to create a profile from a MIDI chart, or reload a device file.");
        } else if ui.available_width()
            >= tokens::PROJECT_CARD_WIDTH + tokens::DEVICE_CARD_WIDTH * 2.0
        {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(tokens::PROJECT_CARD_WIDTH);
                    for (id, panel) in &self.profiles {
                        if panel.select(ui, id, self.selected == *id) {
                            self.selected.clone_from(id);
                            self.message.clear();
                        }
                    }
                });
                ui.vertical(|ui| self.panel(ui, handle));
            });
        } else {
            let selector = ComboBox::from_label("Device profile")
                .selected_text(&self.selected)
                .show_ui(ui, |ui| {
                    for id in self.profiles.keys() {
                        let row = ui.selectable_value(&mut self.selected, id.clone(), id);
                        if row.changed() {
                            self.message.clear();
                        }
                        probe::identify(&row, &format!("studio.parameter.profile.choice.{id}"));
                    }
                });
            probe::identify(&selector.response, "studio.parameter.profile");
            self.panel(ui, handle);
        }
        if !self.message.is_empty() {
            probe::identify(&ui.label(&self.message), "studio.parameter.status");
        }
    }

    fn panel(&mut self, ui: &mut Ui, handle: &Handle) {
        if let Some(panel) = self.profiles.get_mut(&self.selected) {
            ui.push_id(&self.selected, |ui| {
                panel.show(ui, handle.shared(), &self.selected, &mut self.message);
            });
        }
    }
}
