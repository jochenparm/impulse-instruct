//! Edit transport-synced modulation in the target's own units.

use std::sync::Arc;

use egui::{ComboBox, DragValue, Slider, Ui};

use crate::conductor::Handle;
use crate::engine::params::Parameters;
use crate::model::{InsertId, Modulator, modulation::Shape};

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
