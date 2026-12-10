//! Edit transport-synced modulation in the target's own units.

use std::sync::Arc;

use egui::{ComboBox, DragValue, Slider, Ui};

use crate::command::Command;
use crate::conductor::Handle;
use crate::engine::params::Parameters;
use crate::model::{InsertId, ModTarget, Modulator, PPQ, TrackId, modulation::Shape};

#[derive(Default)]
pub(super) struct Modulators {
    track: Option<TrackId>,
    target: Option<ModTarget>,
    edit: Option<Edit>,
}

struct Edit {
    key: (TrackId, ModTarget),
    original: Modulator,
    value: Modulator,
}

impl Modulators {
    pub(super) fn show(&mut self, ui: &mut Ui, handle: &Handle) {
        let view = handle.view();
        let project = &view.session.project;
        ui.heading("Modulators");
        let Some(first) = project.tracks.first() else {
            ui.label("Add a track to modulate a parameter or MIDI controller.");
            return;
        };
        let old_track = self.track;
        let mut id = self
            .track
            .filter(|id| project.track(*id).is_some())
            .unwrap_or(first.id);
        ComboBox::from_label("Track")
            .selected_text(&project.track(id).unwrap().name)
            .show_ui(ui, |ui| {
                for t in &project.tracks {
                    ui.selectable_value(&mut id, t.id, &t.name);
                }
            });
        let Some(track) = project.track(id) else {
            return;
        };
        let existing = || project.modulators.iter().filter(|m| m.track == id);
        if old_track != Some(id) {
            self.track = Some(id);
            self.target = existing().next().map(|m| m.target);
        }
        let target = self.target.get_or_insert(ModTarget::Cc { controller: 1 });
        let mut banks: Vec<(Option<InsertId>, String, Arc<Parameters>)> = Vec::new();
        if let Some(plugin) = &track.instrument
            && let Some(bank) = handle.shared().controls(id, &plugin.plugin)
        {
            banks.push((None, "Instrument".into(), bank));
        }
        for insert in &track.inserts {
            if let Some(bank) = handle.shared().insert_controls(insert.id)
                && bank.plugin == insert.plugin
            {
                banks.push((
                    Some(insert.id),
                    format!("{} · {}", insert.id, insert.plugin),
                    bank,
                ));
            }
        }
        let param = |insert, id| {
            banks
                .iter()
                .find(|(slot, _, _)| *slot == insert)
                .and_then(|(_, label, bank)| Some((label, bank.get(id)?)))
        };
        let name = |target| match target {
            ModTarget::Cc { controller } => format!("CC {controller}"),
            ModTarget::Param { insert, id } => match param(insert, id) {
                Some((slot, p)) => format!("{slot} · {}", p.name),
                None => format!(
                    "{} · parameter {id}",
                    insert.map_or("Instrument".into(), |i| i.to_string())
                ),
            },
        };

        ui.menu_button(format!("Target · {}", name(*target)), |ui| {
            if existing().next().is_some() {
                ui.label("Configured");
                for m in existing() {
                    if ui
                        .selectable_value(target, m.target, name(m.target))
                        .clicked()
                    {
                        ui.close();
                    }
                }
                ui.separator();
            }
            if ui.button("MIDI controller").clicked() {
                *target = ModTarget::Cc { controller: 1 };
                ui.close();
            }
            for (slot, label, bank) in &banks {
                ui.menu_button(label, |ui| {
                    for p in bank.info.iter().filter(|p| p.automatable) {
                        let dest = ModTarget::Param {
                            insert: *slot,
                            id: p.id,
                        };
                        if ui.selectable_value(target, dest, &p.name).clicked() {
                            ui.close();
                        }
                    }
                });
            }
        });
        if let ModTarget::Cc { controller } = target {
            ui.add(
                DragValue::new(controller)
                    .range(0..=127)
                    .prefix("Controller "),
            );
            if track.midi_out.is_none() {
                ui.label("Assign a MIDI output to this track to hear its controller.");
            }
        }
        let saved = existing()
            .find(|m| m.target == *target)
            .map(|m| m.modulator);
        let bounds = match *target {
            ModTarget::Cc { .. } => Some((0.0, 127.0, 127)),
            ModTarget::Param { insert, id } => param(insert, id)
                .filter(|(_, p)| p.automatable)
                .map(|(_, p)| (p.min, p.max, p.steps)),
        };
        if let Some((min, max, steps)) = bounds {
            let initial = saved.unwrap_or(Modulator {
                shape: Shape::Sine,
                period_ticks: PPQ,
                min,
                max,
            });
            let key = (track.id, *target);
            let fresh = || Edit {
                key,
                original: initial,
                value: initial,
            };
            let edit = self.edit.get_or_insert_with(fresh);
            if edit.key != key || edit.value == edit.original || edit.value == initial {
                *edit = fresh();
            }
            ComboBox::from_label("Shape")
                .selected_text(format!("{:?}", edit.value.shape))
                .show_ui(ui, |ui| {
                    for shape in [Shape::Sine, Shape::Triangle, Shape::Square, Shape::Saw] {
                        ui.selectable_value(&mut edit.value.shape, shape, format!("{shape:?}"));
                    }
                });
            ui.add(
                DragValue::new(&mut edit.value.period_ticks)
                    .range(1..=u32::MAX)
                    .prefix("Period ")
                    .suffix(" ticks"),
            );
            for (label, value) in [
                ("Minimum", &mut edit.value.min),
                ("Maximum", &mut edit.value.max),
            ] {
                let mut slider = Slider::new(value, min..=max).text(label);
                if steps > 0 && max > min {
                    slider = slider.step_by((max - min) / f64::from(steps));
                }
                ui.add(slider);
            }
            let changed = saved != Some(edit.value) && edit.value.min <= edit.value.max;
            if ui
                .add_enabled(changed, egui::Button::new("Set modulator"))
                .clicked()
            {
                handle.user(
                    "Set modulator",
                    Command::SetModulator {
                        track: id,
                        target: *target,
                        modulator: Some(edit.value),
                    },
                );
            }
        } else {
            ui.label("The plugin parameter is unavailable.");
        }
        if saved.is_some() && ui.button("Remove modulator").clicked() {
            handle.user(
                "Remove modulator",
                Command::SetModulator {
                    track: id,
                    target: *target,
                    modulator: None,
                },
            );
            self.edit = None;
        }
    }
}
