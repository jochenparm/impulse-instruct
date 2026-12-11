//! Studio shares the MIDI panels with the classic shell. Audio setup is global.
mod audio;
mod learn;
mod mixer;
mod track_output;

use super::{Workspace, kit, style, tokens};
use crate::ui::{devices::Devices, midi_panel::MidiPanel, monitor::MonitorPanel, routing::Routing};
use egui::{ScrollArea, Ui};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    #[default]
    Monitor,
    Routing,
    Devices,
    Audio,
    Mixer,
}

#[derive(Default)]
pub(super) struct Studio {
    page: Page,
    monitor: MonitorPanel,
    routing: Routing,
    devices: Devices,
    learn: learn::Learn,
    audio: audio::Setup,
    mixer: crate::ui::mixer_routing::MixerRouting,
    output: track_output::TrackOutput,
}

impl Studio {
    pub(super) fn open_audio(&mut self) {
        self.page = Page::Audio;
    }

    pub(super) fn reset_project(&mut self) {
        self.monitor = MonitorPanel::default();
        self.routing = Routing::default();
        self.output = track_output::TrackOutput::default();
        self.learn = learn::Learn::default();
        self.mixer = Default::default();
    }
}

pub(super) fn show(ui: &mut Ui, workspace: &mut Workspace, view: &crate::conductor::View) {
    let studio = &mut workspace.studio;
    ui.horizontal_wrapped(|ui| {
        ui.heading("Studio");
        if kit::button(ui, "studio.gallery", "Component gallery").clicked() {
            workspace.gallery.open = true;
        }
    });
    ui.horizontal_wrapped(|ui| {
        for (page, id, label) in [
            (Page::Monitor, "studio.monitor", "Monitor"),
            (Page::Routing, "studio.routing", "Routing"),
            (Page::Devices, "studio.devices", "MIDI devices"),
            (Page::Audio, "studio.audio", "Audio"),
            (Page::Mixer, "studio.mixer", "Mixer routing"),
        ] {
            if kit::pill(ui, id, label, studio.page == page).clicked() {
                studio.page = page;
            }
        }
    });
    ui.add_space(tokens::SPACE_SM);
    let handle = &workspace.handle;
    ScrollArea::both()
        .id_salt(("studio-content", studio.page as u8))
        .show(ui, |ui| {
            style::panel().show(ui, |ui| match studio.page {
                Page::Monitor => {
                    studio
                        .monitor
                        .panel(ui, &view.session.project, handle, MidiPanel::Studio)
                }
                Page::Routing => {
                    let panel = egui::CollapsingHeader::new("Track MIDI output").show(ui, |ui| {
                        studio.output.show(ui, &view.session.project, handle)
                    });
                    crate::ui::probe::identify(&panel.header_response, "studio.track-output");
                    studio
                        .routing
                        .panel(ui, &view.session.project, handle, MidiPanel::Studio);
                }
                Page::Devices => {
                    studio.learn.show(ui, handle, view);
                    ui.separator();
                    studio.devices.show_midi(ui, handle, MidiPanel::Studio);
                }
                Page::Mixer => mixer::show(
                    ui,
                    &mut studio.mixer,
                    &mut workspace.selection,
                    view,
                    &workspace.engine,
                    handle,
                ),
                Page::Audio => studio.audio.show(ui, &workspace.engine),
            });
        });
}
