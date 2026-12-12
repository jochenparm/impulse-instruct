//! Signal levels and routing for tracks, buses and the master output.
use crate::{
    api::EngineApi,
    conductor::{Handle, View},
    engine::supervisor::ListenPoint,
    ui::{
        meters,
        mixer_routing::MixerRouting,
        next::{Selection, kit, style, tokens},
    },
};
use egui::Ui;

pub(super) fn show(
    ui: &mut Ui,
    routing: &mut MixerRouting,
    selection: &mut crate::ui::next::selection::EditSelection,
    view: &View,
    engine: &EngineApi,
    handle: &Handle,
) {
    let project = &view.session.project;
    let selected = match selection.focus {
        Selection::Track(id) | Selection::Clip(id, _) => Some(id),
        Selection::None => None,
    };
    let mut track_id = selected
        .filter(|id| project.track(*id).is_some())
        .or_else(|| project.tracks.first().map(|t| t.id));
    let levels = engine
        .supervisor
        .iter()
        .flat_map(|s| s.levels())
        .collect::<Vec<_>>();
    let meter = |ui: &mut Ui, prefix: &str, name: &str, point| {
        let level = levels.iter().find(|l| l.point == point);
        ui.horizontal(|ui| kit::stereo_levels(ui, prefix, name, level.map(|l| (l.level, l.held))));
    };
    style::panel().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.heading("Signal levels");
        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label("Master");
                meter(ui, "mixer.master", "Master", ListenPoint::Master);
            });
            for track in &project.tracks {
                let prefix = format!("mixer.track.{}", track.id.0);
                ui.vertical(|ui| {
                    if kit::track_chip(
                        ui,
                        &format!("{prefix}.select"),
                        &track.name,
                        tokens::TRACKS[usize::from(track.color) % tokens::TRACKS.len()].1,
                        track_id == Some(track.id),
                    )
                    .clicked()
                    {
                        track_id = Some(track.id);
                        selection.track(track.id);
                    }
                    meter(ui, &prefix, &track.name, ListenPoint::Track(track.id));
                });
            }
            for bus in &project.buses {
                ui.vertical(|ui| {
                    ui.label(&bus.name);
                    meter(
                        ui,
                        &format!("mixer.bus.{}", bus.id.0),
                        &bus.name,
                        ListenPoint::Bus(bus.id),
                    );
                });
            }
        });
    });
    if let (Some(supervisor), Some(stats)) = (&engine.supervisor, &engine.stats) {
        style::panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong("Engine");
                let audio = engine.audio.info();
                meters::engine_line(
                    ui,
                    stats.line(),
                    &supervisor.status(),
                    audio.as_ref().map(|a| &a.chains),
                );
            });
        });
    }
    routing.show(ui, view, track_id, engine, handle, style::panel());
}
