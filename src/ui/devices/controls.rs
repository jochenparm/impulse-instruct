use crate::{
    conductor::Shared,
    midi::{
        device::{self, DeviceProfile, Message, Parameter, ParameterSend, TemplateByte, Variable},
        router::PortInfo,
    },
    ui::{
        next::{kit, kit::icon::Icon, style, tokens},
        probe,
    },
};
use egui::{Button, ComboBox, DragValue, Stroke, Ui};
use std::collections::BTreeMap;

pub(super) struct Panel {
    profile: Result<DeviceProfile, String>,
    destination: Option<PortInfo>,
    channel: u8,
    values: BTreeMap<String, f32>,
}

impl Panel {
    pub fn load(profile: Result<DeviceProfile, String>, previous: Option<Self>) -> Self {
        if let Some(old) = previous
            && old.profile == profile
        {
            return old;
        }
        Self {
            profile,
            destination: None,
            channel: 1,
            values: BTreeMap::new(),
        }
    }

    pub fn select(&self, ui: &mut Ui, id: &str, selected: bool) -> bool {
        let title = match &self.profile {
            Ok(p) => format!(
                "{} · {}",
                p.definition().name,
                if p.reviewed() {
                    "reviewed"
                } else {
                    "not reviewed"
                }
            ),
            Err(_) => format!("{id} · unreadable"),
        };
        let text = if let Some(port) = &self.destination {
            format!("{title}\n{} · Ch {}", port.name, self.channel)
        } else {
            title
        };
        let mut button = Button::new(&text)
            .selected(selected)
            .wrap()
            .min_size(egui::vec2(ui.available_width(), tokens::KNOB_SIZE));
        if self.profile.as_ref().is_ok_and(|p| !p.reviewed()) {
            button = button.stroke(Stroke::new(tokens::HAIRLINE, tokens::AGENT));
        }
        let response = ui.add(button);
        probe::identify(&response, &format!("studio.parameter.profile.choice.{id}"));
        kit::clicked_on(&response, id.to_owned())
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &Shared, id: &str, status: &mut String) {
        let profile = match &mut self.profile {
            Ok(p) => p,
            Err(why) => {
                ui.colored_label(ui.visuals().error_fg_color, &*why);
                return;
            }
        };
        let ports = &shared.routing().ports;
        if self
            .destination
            .as_ref()
            .is_some_and(|p| !ports.contains(p))
        {
            self.destination = None;
            *status = "MIDI output disconnected. Choose an output to resume.".into();
        }
        let mut review = None;
        ui.horizontal_wrapped(|ui| {
            ui.heading(&profile.definition().name);
            let mut reviewed = profile.reviewed();
            let check = ui
                .checkbox(&mut reviewed, "Profile reviewed")
                .on_hover_text(
                    "Check the chart against the manual. SysEx messages have separate permissions.",
                );
            probe::identify(&check, "studio.profile.review");
            if kit::clicked_on(&check, (profile.digest(), profile.reviewed())) {
                review = Some((None, reviewed));
            }
            output(ui, &mut self.destination, ports);
            probe::identify(
                &ui.add(
                    DragValue::new(&mut self.channel)
                        .range(1..=16)
                        .prefix("Ch "),
                )
                .accessible_name("MIDI channel"),
                "studio.parameter.channel",
            );
        });
        let output = self.destination.as_ref();
        let mut controls = Controls {
            profile,
            channel: self.channel - 1,
            output: output.map(PortInfo::addr),
            values: &mut self.values,
            review,
            pending: None,
        };
        ui.push_id(controls.target(), |ui| controls.show(ui));
        if let Some((name, checked)) = controls.review {
            *status = profile
                .set_review(&device::profile_dir(), id, name.as_deref(), checked)
                .err()
                .unwrap_or_default();
        } else if let (Some(request), Some(port)) = (controls.pending, output) {
            *status = match request
                .and_then(|param| device::send_displayed(shared, id, profile, port, param))
            {
                Ok(()) => format!("Queued for {} · Ch {}", port.name, self.channel),
                Err(why) => why,
            };
        }
    }
}

struct Controls<'a> {
    profile: &'a DeviceProfile,
    channel: u8,
    output: Option<crate::midi::seq::Addr>,
    values: &'a mut BTreeMap<String, f32>,
    review: Option<(Option<String>, bool)>,
    pending: Option<Result<ParameterSend, String>>,
}

impl Controls<'_> {
    fn target(&self) -> ([u8; 32], Option<crate::midi::seq::Addr>, u8) {
        (self.profile.digest(), self.output, self.channel)
    }

    fn show(&mut self, ui: &mut Ui) {
        let device = self.profile.definition();
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        let mut sysex = Vec::new();
        for (name, p) in &device.parameters {
            let number = match &p.message {
                Message::Sysex { template } => {
                    sysex.push((name.as_str(), p, template.as_slice()));
                    continue;
                }
                Message::Nrpn { number } => format!("NRPN {}:{}", number >> 7, number & 127),
                Message::Cc { controller } => format!("CC {controller}"),
            };
            groups
                .entry(p.group.as_deref().unwrap_or("Controllers"))
                .or_default()
                .push((name, p, number));
        }
        if !groups.is_empty() {
            style::inner_card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    for (group, controls) in groups {
                        let width = (controls.len() as f32 * tokens::LAUNCH_WIDTH)
                            .min(ui.available_width().max(tokens::DEVICE_CARD_WIDTH));
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            ui.strong(group);
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                for (name, p, number) in controls {
                                    self.knob(ui, name, p, &number);
                                }
                            });
                        });
                    }
                });
            });
        }
        let programs = !device.programs.is_empty();
        if programs && !sysex.is_empty() && ui.available_width() >= 2. * tokens::DEVICE_CARD_WIDTH {
            ui.columns(2, |cols| {
                self.programs(&mut cols[0]);
                self.messages(&mut cols[1], &sysex);
            });
        } else {
            if programs {
                self.programs(ui);
            }
            if !sysex.is_empty() {
                self.messages(ui, &sysex);
            }
        }
    }

    fn programs(&mut self, ui: &mut Ui) {
        style::inner_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("Programs");
            for (&number, name) in &self.profile.definition().programs {
                let response = ui.add_enabled(
                    self.output.is_some(),
                    Button::new(format!("{number:03}     {name}"))
                        .min_size(egui::vec2(ui.available_width(), tokens::BUTTON_HEIGHT))
                        .wrap(),
                );
                probe::identify(&response, &format!("studio.program.{number}"));
                if kit::clicked_on(&response, (self.target(), number)) {
                    self.pending = Some(ParameterSend::program(self.profile, self.channel, number));
                }
            }
        });
    }

    fn messages(&mut self, ui: &mut Ui, sysex: &[(&str, &Parameter, &[TemplateByte])]) {
        style::inner_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("SysEx");
            for &(name, p, template) in sysex {
                let id = format!("studio.sysex.{name}");
                let reviewed = self.profile.sysex_reviewed(name);
                let mut checked = reviewed;
                ui.horizontal_wrapped(|ui| {
                    ui.strong(name);
                    ui.weak(format!("{} bytes", template.len() + 2));
                    let check = ui.checkbox(&mut checked, "Reviewed");
                    probe::identify(&check, &format!("{id}.review"));
                    if kit::clicked_on(&check, (self.target(), name.to_owned(), reviewed)) {
                        self.review = Some((Some(name.to_owned()), checked));
                    }
                    let stored = self.values.entry(name.into()).or_default();
                    let mut value = (*stored as u16).clamp(p.min, p.max);
                    let field = ui
                        .add(DragValue::new(&mut value).range(p.min..=p.max))
                        .accessible_name(format!("{name} value"));
                    *stored = f32::from(value);
                    probe::identify(&field, &format!("{id}.value"));
                    let active = self.output.is_some() && checked && reviewed;
                    let send = ui
                        .add_enabled_ui(active, |ui| {
                            kit::icon_action(
                                ui,
                                &format!("{id}.send"),
                                &format!("Send {name}"),
                                if checked { Icon::MidiOut } else { Icon::Lock },
                            )
                        })
                        .inner;
                    if kit::clicked_on(&send, (self.target(), name.to_owned(), value, active)) {
                        self.pending = Some(ParameterSend::prepare(
                            self.profile,
                            name,
                            self.channel,
                            value,
                        ));
                    }
                });
                probe::identify(&ui.monospace(frame(template)), &format!("{id}.frame"));
            }
        });
    }

    fn knob(&mut self, ui: &mut Ui, name: &str, p: &Parameter, number: &str) {
        let target = self.target();
        let value = self.values.entry(name.into()).or_default();
        let span = f32::from(p.max - p.min);
        let read = |v: f32| p.min + (v * span).round() as u16;
        let before = read(*value);
        let clicked = ui
            .vertical(|ui| {
                ui.set_width(tokens::LAUNCH_WIDTH - tokens::SPACE_SM);
                let r = ui
                    .add_enabled_ui(self.output.is_some(), |ui| {
                        kit::parameter_knob(
                            ui,
                            &format!("studio.knob.{name}"),
                            name,
                            value,
                            tokens::TEXT,
                            kit::KnobFace {
                                readout: Some(&before.to_string()),
                                step: Some(1.0 / span.max(1.0)),
                                ..Default::default()
                            },
                        )
                    })
                    .inner;
                ui.weak(number);
                let clicked = kit::clicked_on(&r, (target, name.to_owned(), before));
                r.on_hover_text(format!(
                    "{name} · {number} · {}–{} · Click to send",
                    p.min, p.max
                ));
                clicked
            })
            .inner;
        let after = read(*value);
        if before != after || clicked {
            self.pending = Some(ParameterSend::prepare(
                self.profile,
                name,
                self.channel,
                after,
            ));
        }
    }
}

fn output(ui: &mut Ui, selected: &mut Option<PortInfo>, ports: &[PortInfo]) {
    ui.label("Sends to");
    let pick = ComboBox::from_id_salt("destination")
        .selected_text(selected.as_ref().map_or("Off", |p| p.name.as_str()))
        .show_ui(ui, |ui| {
            let off = ui.selectable_value(selected, None, "Off");
            probe::identify(&off, "studio.parameter.destination.off");
            for port in ports.iter().filter(|p| p.output) {
                let label = format!("{} ({}:{})", port.name, port.client, port.port);
                let row = ui.selectable_label(selected.as_ref() == Some(port), label);
                if kit::clicked_on(&row, port.clone()) {
                    *selected = Some(port.clone());
                    ui.close();
                }
                probe::identify(
                    &row,
                    &format!(
                        "studio.parameter.destination.choice.{}.{}",
                        port.client, port.port
                    ),
                );
            }
        });
    probe::identify(&pick.response, "studio.parameter.destination");
}

fn frame(bytes: &[TemplateByte]) -> String {
    let mut result = String::from("F0");
    for b in bytes {
        result.push_str(&match b {
            TemplateByte::Literal(byte) => format!(" {byte:02X}"),
            TemplateByte::Variable(Variable::Channel) => " [ch]".into(),
            TemplateByte::Variable(Variable::ValueLsb) => " [lsb]".into(),
            TemplateByte::Variable(Variable::ValueMsb) => " [msb]".into(),
        });
    }
    result.push_str(" F7");
    result
}
