//! Where the selected track sends its scheduled MIDI notes.
use super::super::kit;
use crate::{
    command::Command,
    conductor::Handle,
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
                        if ui.button(&port.name).clicked() {
                            self.port.clone_from(&port.name);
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
