//! Studio configures MIDI, mixer routing and the global audio output.
mod audio;
mod learn;
mod mixer;
#[cfg(test)]
mod monitor_tests;
mod track_output;

use super::{Workspace, kit, kit::icon::Icon, style, tokens};
use crate::ui::{devices::Devices, monitor::MonitorPanel, routing::Routing};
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
    pub(super) fn sample_load(&mut self, load: f32) {
        self.audio.history.sample(std::time::Instant::now(), load);
    }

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

pub(super) fn header(ui: &mut Ui, workspace: &mut Workspace, view: &crate::conductor::View) {
    let studio = &mut workspace.studio;
    let gap = if ui.available_size_before_wrap().x < tokens::STUDIO_TABS_WIDTH {
        tokens::SPACE_XS * 0.5
    } else {
        tokens::SPACE_XS
    };
    let button = tokens::BUTTON_HEIGHT + gap;
    if ui.available_size_before_wrap().x < 6.0 * button {
        ui.end_row();
    }
    let labelled = ui.available_size_before_wrap().x >= tokens::STUDIO_TABS_WIDTH + button * 2.0;
    ui.spacing_mut().item_spacing.x = gap;
    egui::Frame::new()
        .fill(tokens::GROUND)
        .corner_radius(tokens::RADIUS_PILL)
        .show(ui, |ui| {
            for (page, id, label, icon) in [
                (
                    Page::Monitor,
                    "studio.monitor",
                    "MIDI monitor",
                    Icon::Monitor,
                ),
                (
                    Page::Routing,
                    "studio.routing",
                    "MIDI routing",
                    Icon::Routing,
                ),
                (Page::Devices, "studio.devices", "Devices", Icon::Devices),
                (Page::Audio, "studio.audio", "Audio", Icon::Audio),
            ] {
                if kit::segment(ui, id, label, icon, studio.page == page, labelled).clicked() {
                    studio.page = page;
                }
            }
        });
    if kit::icon_button(
        ui,
        "studio.mixer",
        "Mixer routing",
        Icon::Mixer,
        studio.page == Page::Mixer,
    )
    .clicked()
    {
        studio.page = Page::Mixer;
    }
    if kit::icon_action(ui, "studio.gallery", "Component gallery", Icon::Gallery)
        .on_hover_text("Component gallery")
        .clicked()
    {
        workspace.gallery.open = true;
    }
    if studio.page == Page::Devices {
        studio.devices.add_profile(ui);
    }
    if studio.page == Page::Monitor {
        if ui.available_size_before_wrap().x < 4.0 * button - gap {
            ui.end_row();
        }
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_size_before_wrap().x, tokens::BUTTON_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| studio.monitor.actions(ui, &workspace.handle, view.epoch()),
        );
    }
}

pub(super) fn show(ui: &mut Ui, workspace: &mut Workspace, view: &crate::conductor::View) {
    let studio = &mut workspace.studio;
    let handle = &workspace.handle;
    if studio.page == Page::Monitor {
        if studio.monitor.show(ui, view, handle) {
            studio.page = Page::Devices;
        }
        return;
    }
    ScrollArea::both()
        .id_salt(("studio-content", studio.page as u8))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = tokens::SPACE_SM;
            match studio.page {
                Page::Monitor => unreachable!(),
                Page::Routing => {
                    card(ui, |ui| {
                        studio.routing.show(ui, view, handle);
                    });
                    card(ui, |ui| {
                        let group = egui::CollapsingHeader::new("Track MIDI output")
                            .show(ui, |ui| {
                                studio.output.show(ui, &view.session.project, handle)
                            });
                        crate::ui::probe::identify(&group.header_response, "studio.track-output");
                    });
                }
                Page::Devices => {
                    card(ui, |ui| {
                        studio.devices.parameters(
                            ui,
                            handle,
                            workspace.agent.chart_model.as_deref(),
                        )
                    });
                    pair(
                        ui,
                        tokens::DEVICE_CARD_WIDTH,
                        |ui| studio.learn.show(ui, handle, view),
                        |ui| studio.devices.clock(ui, handle),
                    );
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
            }
        });
}

fn card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    style::panel()
        .inner_margin(tokens::SPACE_LG as i8)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            contents(ui);
        });
}

/// Keep related settings side by side while the center can fit two device cards.
fn pair(ui: &mut Ui, width: f32, first: impl FnOnce(&mut Ui), second: impl FnOnce(&mut Ui)) {
    if ui.available_width() >= 2.0 * width + tokens::PANEL_GAP {
        ui.columns(2, |cols| {
            card(&mut cols[0], first);
            card(&mut cols[1], second);
        });
    } else {
        card(ui, first);
        card(ui, second);
    }
}
