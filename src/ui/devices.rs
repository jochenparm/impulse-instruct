//! Studio clock ports and named parameters for hardware devices.

use egui::{ComboBox, Ui};

use crate::conductor::Handle;
use crate::midi::{device, studio};
use crate::ui::widgets;

#[derive(Default)]
pub struct Devices {
    modulators: super::modulators::Modulators,
    profiles: Option<Vec<String>>,
    selected: Option<String>,
    profile: Option<device::DeviceProfile>,
    destination: Option<String>,
    monitor_port: Option<String>,
    parameter: String,
    channel: u8,
    value: u16,
    message: String,
}

fn port_picker<'a>(
    ui: &mut Ui,
    label: &str,
    selected: &mut Option<String>,
    ports: impl Iterator<Item = &'a str>,
) {
    ComboBox::from_label(label)
        .selected_text(selected.as_deref().unwrap_or("Off"))
        .show_ui(ui, |ui| {
            ui.selectable_value(selected, None, "Off");
            for name in ports {
                ui.selectable_value(selected, Some(name.to_string()), name);
            }
        });
}

impl Devices {
    pub fn show(&mut self, ui: &mut Ui, handle: &Handle) {
        let shared = handle.shared();
        let ports = &shared.routing().ports;
        let inputs = || ports.iter().filter(|p| p.input).map(|p| p.name.as_str());
        let outputs = || ports.iter().filter(|p| p.output).map(|p| p.name.as_str());
        let studio = shared.studio();
        let mut clock = studio.clock.clone();
        widgets::section_header(ui, "MIDI CLOCK");
        port_picker(ui, "Follow clock from", &mut clock.input, inputs());
        port_picker(ui, "Send clock to", &mut clock.output, outputs());
        if clock != studio.clock {
            self.message = studio::update_settings(shared, None, Some(clock))
                .err()
                .unwrap_or_default();
        }

        widgets::section_header(ui, "DEVICE PARAMETERS");
        let refresh = ui.button("Reload profiles").clicked();
        if self.profiles.is_none() || refresh {
            self.profiles = Some(
                device::list_profiles(&device::profile_dir()).unwrap_or_else(|why| {
                    self.message = why;
                    Vec::new()
                }),
            );
        }
        if refresh
            && !studio.profiles.is_empty()
            && let Err(why) = studio::edit(shared, |_| {})
        {
            self.message = why;
        }
        port_picker(
            ui,
            "Monitor port",
            &mut self.monitor_port,
            ports.iter().map(|p| p.name.as_str()),
        );
        if let Some(port) = &self.monitor_port {
            let previous = studio.profiles.get(port).cloned();
            let mut selected = previous.clone();
            port_picker(
                ui,
                "Monitor profile",
                &mut selected,
                self.profiles.iter().flatten().map(String::as_str),
            );
            if previous != selected {
                self.message = studio::edit(shared, |studio| {
                    if let Some(id) = selected {
                        studio.profiles.insert(port.clone(), id);
                    } else {
                        studio.profiles.remove(port);
                    }
                })
                .err()
                .unwrap_or_default();
            }
        }
        let previous = self.selected.clone();
        ComboBox::from_label("Device profile")
            .selected_text(self.selected.as_deref().unwrap_or("Select a profile"))
            .show_ui(ui, |ui| {
                for id in self.profiles.iter().flatten() {
                    ui.selectable_value(&mut self.selected, Some(id.clone()), id);
                }
            });
        if (previous != self.selected || refresh)
            && let Some(id) = self.selected.as_ref()
        {
            match device::load_profile(&device::profile_dir(), id) {
                Ok(profile) => {
                    self.parameter = profile
                        .definition()
                        .parameters
                        .keys()
                        .next()
                        .cloned()
                        .unwrap_or_default();
                    self.profile = Some(profile);
                    self.message.clear();
                }
                Err(why) => {
                    self.profile = None;
                    self.message = why;
                }
            }
        }
        if let (Some(id), Some(profile)) = (&self.selected, &self.profile) {
            port_picker(ui, "Send parameter to", &mut self.destination, outputs());
            let definition = profile.definition();
            ComboBox::from_label("Parameter")
                .selected_text(&self.parameter)
                .show_ui(ui, |ui| {
                    for name in definition.parameters.keys() {
                        ui.selectable_value(&mut self.parameter, name.clone(), name);
                    }
                });
            if let Some(param) = definition.parameters.get(&self.parameter) {
                let mut channel = self.channel + 1;
                ui.add(egui::Slider::new(&mut channel, 1..=16).text("Channel"));
                self.channel = channel - 1;
                self.value = self.value.clamp(param.min, param.max);
                ui.add(egui::Slider::new(&mut self.value, param.min..=param.max).text("Value"));
                let needs_review =
                    matches!(param.message, device::Message::Sysex { .. }) && !profile.reviewed();
                if needs_review {
                    ui.label("Review this device file to enable SysEx.");
                }
                if ui
                    .add_enabled(
                        self.destination.is_some() && !needs_review,
                        egui::Button::new("Send"),
                    )
                    .clicked()
                    && let Some(port) = &self.destination
                {
                    self.message = match device::send(
                        shared,
                        id,
                        port,
                        &self.parameter,
                        self.channel,
                        self.value,
                    ) {
                        Ok(()) => format!("Queued {} for {port}", self.parameter),
                        Err(why) => why,
                    };
                }
            }
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
        ui.separator();
        self.modulators.show(ui, handle);
    }
}
