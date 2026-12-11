//! Studio clock ports and named parameters for hardware devices.

use egui::{ComboBox, Ui};

use crate::conductor::Handle;
use crate::midi::{device, studio};
use crate::ui::{midi_panel::MidiPanel, probe};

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

fn picker<'a>(
    ui: &mut Ui,
    label: &str,
    id: &str,
    selected: &mut Option<String>,
    choices: impl Iterator<Item = (String, &'a str)>,
) {
    let pick = ComboBox::from_label(label)
        .selected_text(selected.as_deref().unwrap_or("Off"))
        .show_ui(ui, |ui| {
            let off = ui.selectable_value(selected, None, "Off");
            probe::identify(&off, &format!("{id}.off"));
            for (key, name) in choices {
                let row = ui.selectable_value(selected, Some(name.to_owned()), name);
                probe::identify(&row, &format!("{id}.choice.{key}"));
            }
            let viewport = ui.interact(
                ui.min_rect().intersect(ui.clip_rect()),
                ui.make_persistent_id("choices-viewport"),
                egui::Sense::hover(),
            );
            viewport.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ScrollView, true, label));
            probe::identify(&viewport, &format!("{id}.choices"));
        });
    probe::identify(&pick.response, id);
}

fn port_choice(port: &crate::midi::router::PortInfo) -> (String, &str) {
    (format!("{}.{}", port.client, port.port), &port.name)
}

impl Devices {
    pub fn show(&mut self, ui: &mut Ui, handle: &Handle) {
        self.clock(ui, handle, MidiPanel::Classic);
        self.parameters(ui, handle, MidiPanel::Classic);
        ui.separator();
        self.modulators.show(ui, handle);
    }

    pub(super) fn clock(&mut self, ui: &mut Ui, handle: &Handle, style: MidiPanel) {
        let shared = handle.shared();
        let ports = &shared.routing().ports;
        let inputs = || ports.iter().filter(|p| p.input).map(port_choice);
        let outputs = || ports.iter().filter(|p| p.output).map(port_choice);
        let studio = shared.studio();
        let mut clock = studio.clock.clone();
        style.heading(ui, "MIDI clock");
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
    }
    pub(super) fn parameters(&mut self, ui: &mut Ui, handle: &Handle, style: MidiPanel) {
        let shared = handle.shared();
        let ports = &shared.routing().ports;
        let outputs = || ports.iter().filter(|p| p.output).map(port_choice);
        let studio = shared.studio();
        style.heading(ui, "Device parameters");
        let refresh = style
            .button(ui, "studio.profiles.reload", "Reload profiles")
            .clicked();
        if self.profiles.is_none() || refresh {
            self.profiles = Some(
                device::list_profiles(&device::profile_dir()).unwrap_or_else(|why| {
                    self.message = why;
                    Vec::new()
                }),
            );
        }
        if refresh {
            studio::reload_profiles(shared);
        }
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
                    .iter()
                    .flatten()
                    .map(|name| (name.clone(), name.as_str())),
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
        let profile_picker = ComboBox::from_label("Device profile")
            .selected_text(self.selected.as_deref().unwrap_or("Select a profile"))
            .show_ui(ui, |ui| {
                for id in self.profiles.iter().flatten() {
                    let row = ui.selectable_value(&mut self.selected, Some(id.clone()), id);
                    probe::identify(&row, &format!("studio.parameter.profile.choice.{id}"));
                }
            });
        probe::identify(&profile_picker.response, "studio.parameter.profile");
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
            picker(
                ui,
                "Send parameter to",
                "studio.parameter.destination",
                &mut self.destination,
                outputs(),
            );
            let definition = profile.definition();
            let parameter_picker = ComboBox::from_label("Parameter")
                .selected_text(&self.parameter)
                .show_ui(ui, |ui| {
                    for name in definition.parameters.keys() {
                        let row = ui.selectable_value(&mut self.parameter, name.clone(), name);
                        probe::identify(&row, &format!("studio.parameter.select.choice.{name}"));
                    }
                });
            probe::identify(&parameter_picker.response, "studio.parameter.select");
            if let Some(param) = definition.parameters.get(&self.parameter) {
                let mut channel = self.channel + 1;
                probe::identify(
                    &ui.add(egui::Slider::new(&mut channel, 1..=16).text("Channel")),
                    "studio.parameter.channel",
                );
                self.channel = channel - 1;
                self.value = self.value.clamp(param.min, param.max);
                probe::identify(
                    &ui.add(
                        egui::Slider::new(&mut self.value, param.min..=param.max).text("Value"),
                    ),
                    "studio.parameter.value",
                );
                let needs_review =
                    matches!(param.message, device::Message::Sysex { .. }) && !profile.reviewed();
                if needs_review {
                    ui.label("Review this device file to enable SysEx.");
                }
                if self.destination.is_none() {
                    ui.label("Choose a destination to send this parameter.");
                }
                let send = ui.add_enabled(
                    self.destination.is_some() && !needs_review,
                    egui::Button::new("Send"),
                );
                if probe::identified(send, "studio.parameter.send").clicked()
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
            probe::identify(&ui.label(&self.message), "studio.parameter.status");
        }
    }
}
