//! Edit transport-synced modulation in the target's own units.

use std::sync::Arc;

use egui::{ComboBox, DragValue, Slider, Ui};

use crate::command::Command;
use crate::conductor::Handle;
use crate::engine::params::Parameters;
use crate::model::{InsertId, ModTarget, Modulator, TrackId, modulation::Shape};

#[derive(Default)]
pub(super) struct Modulators {
    track: Option<TrackId>,
    target: Option<ModTarget>,
    edit: Option<Edit>,
}

struct Edit {
    key: (u64, TrackId, ModTarget),
    original: Option<Modulator>,
    value: Modulator,
}

/// Only live parameter banks for plugins still mounted on this track.
pub(super) fn parameter_banks(
    track: &crate::model::Track,
    handle: &Handle,
) -> Vec<(Option<InsertId>, String, Arc<Parameters>)> {
    let mut banks: Vec<(Option<InsertId>, String, Arc<Parameters>)> = Vec::new();
    if let Some(plugin) = &track.instrument
        && let Some(bank) = handle.shared().controls(track.id, &plugin.plugin)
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
    banks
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
        let banks = parameter_banks(track, handle);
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
                    let frame = egui::Frame::menu(ui.style());
                    let height = ui.ctx().content_rect().height() - frame.total_margin().sum().y;
                    let list = egui::ScrollArea::vertical()
                        .max_height(height)
                        .show(ui, |ui| {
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
                    super::probe::mark(
                        ui,
                        "parameter-list",
                        "Modulation parameters",
                        list.inner_rect,
                    );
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
            .map(|m| &m.modulator);
        let bounds = match *target {
            ModTarget::Cc { .. } => Some((0.0, 127.0, 127)),
            ModTarget::Param { insert, id } => param(insert, id)
                .filter(|(_, p)| p.automatable)
                .map(|(_, p)| (p.min, p.max, p.steps)),
        };
        if let Some((min, max, steps)) = bounds {
            let key = (view.epoch(), track.id, *target);
            let fresh = || Edit {
                key,
                original: saved.cloned(),
                value: saved.cloned().unwrap_or_else(|| Modulator {
                    min,
                    max,
                    ..Modulator::default()
                }),
            };
            let edit = self.edit.get_or_insert_with(fresh);
            if edit.key != key || edit.original.as_ref() != saved {
                *edit = fresh();
            }
            shape_controls(ui, &mut edit.value);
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
            let changed = saved != Some(&edit.value) && edit.value.check(*target).is_ok();
            if ui
                .add_enabled(changed, egui::Button::new("Set modulator"))
                .clicked()
            {
                handle.user(
                    "Set modulator",
                    Command::SetModulator {
                        track: id,
                        target: *target,
                        modulator: Some(edit.value.clone()),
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

pub(super) fn shape_controls(ui: &mut Ui, m: &mut Modulator) {
    use Shape::{Envelope, Random, Saw, Sine, Square, Step, Triangle};
    let label = |shape| match shape {
        Sine => "Sine",
        Triangle => "Triangle",
        Square => "Square",
        Saw => "Saw",
        Random => "Random (sample and hold)",
        Step => "Step",
        Envelope => "Note envelope",
    };
    let choices = ComboBox::from_label("Shape")
        .selected_text(label(m.shape))
        .show_ui(ui, |ui| {
            for shape in [Sine, Triangle, Square, Saw, Random, Step, Envelope] {
                let item = ui.selectable_value(&mut m.shape, shape, label(shape));
                super::probe::identify(&item, &format!("modulator.shape.{shape:?}"));
                if item.changed() && shape == Step && m.steps.is_empty() {
                    m.steps = vec![0.0, 1.0];
                }
            }
        });
    super::probe::identify(&choices.response, "modulator.shape");
    if m.shape == Envelope {
        let ticks = |ui: &mut Ui, id: &str, name: &str, value: &mut u32| {
            let response = ui.add(DragValue::new(value).prefix(name).suffix(" ticks"));
            super::probe::identify(&response.accessible_name(name.trim()), id);
        };
        ticks(
            ui,
            "modulator.envelope.attack",
            "Attack ",
            &mut m.envelope.attack_ticks,
        );
        ticks(
            ui,
            "modulator.envelope.decay",
            "Decay ",
            &mut m.envelope.decay_ticks,
        );
        let sustain = ui.add(Slider::new(&mut m.envelope.sustain, 0.0..=1.0).text("Sustain"));
        super::probe::identify(&sustain, "modulator.envelope.sustain");
        ticks(
            ui,
            "modulator.envelope.release",
            "Release ",
            &mut m.envelope.release_ticks,
        );
        return;
    }
    let period = match m.shape {
        Random => "Hold ",
        Step => "Step length ",
        _ => "Period ",
    };
    let response = ui.add(
        DragValue::new(&mut m.period_ticks)
            .range(1..=u32::MAX)
            .prefix(period)
            .suffix(" ticks"),
    );
    super::probe::identify(&response.accessible_name(period.trim()), "modulator.period");
    match m.shape {
        Random => {
            let seed = ui.add(DragValue::new(&mut m.seed).prefix("Seed "));
            super::probe::identify(&seed.accessible_name("Seed"), "modulator.seed");
        }
        Step => {
            for (i, level) in m.steps.iter_mut().enumerate() {
                let step = ui.add(Slider::new(level, 0.0..=1.0).text(format!("Step {}", i + 1)));
                super::probe::identify(&step, &format!("modulator.steps.{i}"));
            }
            ui.horizontal(|ui| {
                let add = ui.button("Add step");
                super::probe::identify(&add, "modulator.steps.add");
                if add.clicked() {
                    m.steps.push(*m.steps.last().unwrap_or(&0.0));
                }
                let remove =
                    ui.add_enabled(m.steps.len() > 1, egui::Button::new("Remove last step"));
                super::probe::identify(&remove, "modulator.steps.remove");
                if remove.clicked() {
                    m.steps.pop();
                }
            });
        }
        _ => {}
    }
}
