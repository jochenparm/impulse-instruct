//! Where the selected track sends its scheduled MIDI notes.
use super::super::kit;
use crate::{
    command::Command,
    conductor::Handle,
    midi::router::PortInfo,
    model::{MidiOut, Project, TrackId},
    ui::probe,
};
use egui::{ComboBox, DragValue, TextEdit, Ui};

#[derive(Default)]
pub(super) struct TrackOutput {
    track: Option<TrackId>,
    saved: Option<MidiOut>,
    port: String,
    channel: u8,
}

fn port_choice(ports: &[PortInfo], port: &PortInfo) -> (String, String) {
    let outputs = ports.iter().filter(|p| p.output);
    let duplicate = outputs
        .clone()
        .any(|p| p.addr() != port.addr() && p.name.eq_ignore_ascii_case(&port.name));
    if duplicate || crate::midi::router::find(outputs, &port.name) != Some(port.addr()) {
        let address = format!("{}:{}", port.client, port.port);
        (format!("{} ({address})", port.name), address)
    } else {
        (port.name.clone(), port.name.clone())
    }
}

impl TrackOutput {
    pub(super) fn show(&mut self, ui: &mut Ui, project: &Project, handle: &Handle) {
        let Some(first) = project.tracks.first() else {
            ui.label("Add a track to set its MIDI output.");
            return;
        };
        let selected = self.track.and_then(|id| project.track(id)).unwrap_or(first);
        let mut id = selected.id;
        let pick = ComboBox::from_label("Output track")
            .selected_text(&selected.name)
            .show_ui(ui, |ui| {
                for track in &project.tracks {
                    let row = ui.selectable_value(&mut id, track.id, &track.name);
                    probe::identify(&row, &format!("studio.track-output.track.{}", track.id.0));
                }
            });
        probe::identify(&pick.response, "studio.track-output.track");
        let track = project.track(id).unwrap();
        if self.track != Some(id) || self.saved != track.midi_out {
            self.track = Some(id);
            self.saved.clone_from(&track.midi_out);
            self.port = self
                .saved
                .as_ref()
                .map(|out| out.port.clone())
                .unwrap_or_default();
            self.channel = self.saved.as_ref().map_or(1, |out| out.channel + 1);
        }

        ui.horizontal_wrapped(|ui| {
            let input =
                ui.add(TextEdit::singleline(&mut self.port).hint_text("Port name or client:port"));
            probe::identify(
                &input.accessible_name("MIDI destination"),
                "studio.track-output.port",
            );
            let ports = handle.shared().routing();
            if ports.ports.iter().any(|port| port.output) {
                let pick = ui.menu_button("Available ports", |ui| {
                    for port in ports.ports.iter().filter(|p| p.output) {
                        let (label, destination) = port_choice(&ports.ports, port);
                        let id = format!("studio.track-output.port.{}.{}", port.client, port.port);
                        let row = ui.push_id(&id, |ui| ui.button(label)).inner;
                        probe::identify(&row, &id);
                        if row.clicked() {
                            self.port = destination;
                            ui.close();
                        }
                    }
                });
                probe::identify(&pick.response, "studio.track-output.ports");
            }
            ui.label("Channel");
            let channel = ui.add(DragValue::new(&mut self.channel).range(1..=16));
            probe::identify(
                &channel.accessible_name("Output channel"),
                "studio.track-output.channel",
            );
        });
        let name = self.port.trim();
        let wanted = MidiOut {
            port: name.to_owned(),
            channel: self.channel - 1,
        };
        ui.horizontal_wrapped(|ui| {
            let apply = ui
                .add_enabled_ui(
                    !name.is_empty() && self.saved.as_ref() != Some(&wanted),
                    |ui| kit::button(ui, "studio.track-output.apply", "Set MIDI output"),
                )
                .inner;
            if apply.clicked() {
                handle.user(
                    "Set track MIDI output",
                    Command::SetMidiOut {
                        track: id,
                        port: Some(wanted.port),
                        channel: Some(wanted.channel),
                    },
                );
            }
            let clear = ui
                .add_enabled_ui(self.saved.is_some(), |ui| {
                    kit::button(ui, "studio.track-output.clear", "Disconnect output")
                })
                .inner;
            if clear.clicked() {
                handle.user(
                    "Disconnect track MIDI output",
                    Command::SetMidiOut {
                        track: id,
                        port: None,
                        channel: None,
                    },
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::{io, seq::Addr};

    #[test]
    fn duplicate_outputs_select_their_own_address_and_unique_names_survive_reconnection() {
        let make = |client, name, output| {
            PortInfo::new(name, "MIDI", Addr { client, port: 0 }, false, output)
        };
        let ports = [
            make(120, "Keys", true),
            make(121, "KEYS", true),
            make(122, "Bass", true),
            make(123, "Bass", false),
        ];
        let available: Vec<_> = ports
            .iter()
            .filter(|p| p.output)
            .map(|p| io::Port {
                name: p.name.clone(),
                addr: p.addr(),
            })
            .collect();
        for port in &ports[..2] {
            let (label, destination) = port_choice(&ports, port);
            assert!(label.contains(&destination));
            assert_eq!(destination, format!("{}:0", port.client));
            assert_eq!(io::find_port(&available, &destination), Some(port.addr()));
        }
        let (_, unique) = port_choice(&ports, &ports[2]);
        let reconnected = io::Port {
            name: "Bass:MIDI".into(),
            addr: Addr {
                client: 125,
                port: 1,
            },
        };
        assert_eq!(
            io::find_port(std::slice::from_ref(&reconnected), &unique),
            Some(reconnected.addr)
        );
    }
}
