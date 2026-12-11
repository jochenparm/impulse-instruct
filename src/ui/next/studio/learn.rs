//! Pair incoming controllers with writable parameters on this project's plugins.
use crate::{
    conductor::{Handle, View},
    midi::router::LearnTarget,
    model::{ParamTarget, TrackId},
    ui::{modulators::parameter_banks, next::kit, probe},
};
use egui::{ComboBox, Ui};

#[derive(Default)]
pub(super) struct Learn {
    track: Option<TrackId>,
    target: Option<ParamTarget>,
    error: String,
}

impl Learn {
    pub(super) fn show(&mut self, ui: &mut Ui, handle: &Handle, view: &View) {
        ui.heading("Controller learning");
        let project = &view.session.project;
        let shared = handle.shared();
        let routing = shared.routing();
        if let Some((epoch, target)) = &routing.learning
            && *epoch == view.epoch()
        {
            let name = project
                .track(target.track)
                .map_or_else(|| target.track.to_string(), |t| t.name.clone());
            ui.label(format!(
                "Move a controller to bind {name} · parameter {}",
                target.param.id
            ));
            if kit::button(ui, "studio.learn.cancel", "Cancel learning").clicked() {
                self.error = handle.learn_controller(None).err().unwrap_or_default();
            }
        } else if let Some(first) = project.tracks.first() {
            let old_track = self.track;
            let selected = self.track.and_then(|id| project.track(id)).unwrap_or(first);
            self.track = Some(selected.id);
            let pick = ComboBox::from_label("Controller track")
                .selected_text(&selected.name)
                .show_ui(ui, |ui| {
                    for track in &project.tracks {
                        let row = ui.selectable_value(&mut self.track, Some(track.id), &track.name);
                        probe::identify(&row, &format!("studio.learn.track.{}", track.id.0));
                    }
                });
            probe::identify(&pick.response, "studio.learn.track");
            if self.track != old_track {
                self.target = None;
                self.error.clear();
            }
            let track = project.track(self.track.unwrap()).unwrap();
            let banks = parameter_banks(track, handle);
            let parameters = || {
                banks.iter().flat_map(|(slot, name, bank)| {
                    bank.info.iter().filter(|p| p.automatable).map(move |p| {
                        (
                            ParamTarget {
                                insert: *slot,
                                id: p.id,
                            },
                            name,
                            p,
                        )
                    })
                })
            };
            let selected = parameters()
                .find(|(target, _, _)| Some(*target) == self.target)
                .or_else(|| parameters().next());
            if let Some((target, slot, param)) = selected {
                self.target = Some(target);
                let pick = ComboBox::from_label("Controller parameter")
                    .selected_text(format!("{slot} · {}", param.name))
                    .show_ui(ui, |ui| {
                        for (target, slot, param) in parameters() {
                            let name = format!("{slot} · {}", param.name);
                            let row = ui.selectable_value(&mut self.target, Some(target), name);
                            let slot_id = match target.insert {
                                Some(insert) => format!("insert.{}", insert.0),
                                None => "instrument".to_owned(),
                            };
                            probe::identify(
                                &row,
                                &format!("studio.learn.parameter.{slot_id}.{}", target.id),
                            );
                        }
                    });
                probe::identify(&pick.response, "studio.learn.parameter");
                let learn = ui
                    .add_enabled_ui(routing.client.is_some(), |ui| {
                        kit::button(ui, "studio.learn.start", "Learn controller")
                    })
                    .inner;
                if learn.clicked()
                    && let Some(target) = self
                        .target
                        .and_then(|t| LearnTarget::capture(project, track.id, t))
                {
                    self.error = handle
                        .learn_controller(Some(target))
                        .err()
                        .unwrap_or_default();
                }
                if routing.client.is_none() {
                    ui.label("The MIDI sequencer is unavailable.");
                }
            } else {
                self.target = None;
                ui.label("This track has no available plugin parameters.");
            }
        } else {
            ui.label("Add a track with a plugin to learn a controller.");
        }
        if !self.error.is_empty() {
            ui.label(&self.error);
        }
    }
}
