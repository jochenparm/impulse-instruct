use super::{Chain, Device, Place, identify, kit};
use crate::model::{ModTarget, Modulator, Track, TrackId};
use egui::Ui;

pub(super) fn key(target: ModTarget) -> String {
    match target {
        ModTarget::Cc { controller } => format!("cc.{controller}"),
        ModTarget::Param {
            insert: Some(i),
            id,
        } => format!("insert.{}.{id}", i.0),
        ModTarget::Param { insert: None, id } => format!("instrument.{id}"),
    }
}

pub(super) struct Edit {
    track: TrackId,
    target: ModTarget,
    cc_picker: bool,
    name: String,
    plugin: Option<String>,
    value: Modulator,
}

impl Edit {
    pub(super) fn cc(track: &Track) -> Self {
        let target = ModTarget::Cc { controller: 1 };
        let m = Modulator {
            min: 0.0,
            max: 127.0,
            ..Default::default()
        };
        Self {
            cc_picker: true,
            ..Self::saved(track, target, "MIDI CC".into(), m)
        }
    }
    pub(super) fn saved(track: &Track, target: ModTarget, name: String, value: Modulator) -> Self {
        Self {
            track: track.id,
            target,
            cc_picker: false,
            name,
            plugin: None,
            value,
        }
    }
    pub(super) fn parameter(
        track: TrackId,
        device: &Device,
        id: u32,
        name: String,
        value: Modulator,
    ) -> Self {
        let insert = match device.place {
            Place::Instrument(_) => None,
            Place::Insert(id) => Some(id),
        };
        Self {
            track,
            target: ModTarget::Param { insert, id },
            cc_picker: false,
            name,
            plugin: Some(device.plugin.clone()),
            value,
        }
    }
}

pub(super) fn show(ui: &Ui, chain: &Chain<'_>, draft: &mut Option<Edit>) {
    let Some(edit) = draft else {
        return;
    };
    if edit.track != chain.track.id {
        *draft = None;
        return;
    }
    let mut open = true;
    let mut applied = false;
    egui::Window::new(format!("Modulation · {}", edit.name))
        .id(egui::Id::unique("next.modulator"))
        .open(&mut open)
        .vscroll(true)
        .show(ui.ctx(), |ui| {
            if let ModTarget::Cc { controller } = &mut edit.target {
                if edit.cc_picker {
                    let control = ui.add(
                        egui::DragValue::new(controller)
                            .range(0..=127)
                            .prefix("CC "),
                    );
                    identify(&control, "modulator.target.cc", "Controller");
                    if control.changed() {
                        edit.value = chain
                            .view
                            .session
                            .project
                            .modulators
                            .iter()
                            .find(|m| m.track == edit.track && m.target == edit.target)
                            .map(|m| m.modulator.clone())
                            .unwrap_or_else(|| Modulator {
                                min: 0.0,
                                max: 127.0,
                                ..Default::default()
                            });
                    }
                }
                if chain.track.midi_out.is_none() {
                    ui.label("Assign a MIDI output to this track to hear its controller.");
                }
            }
            let saved = chain
                .view
                .session
                .project
                .modulators
                .iter()
                .find(|m| m.track == edit.track && m.target == edit.target)
                .map(|m| &m.modulator);
            let bounds = match edit.target {
                ModTarget::Cc { .. } => Some((0.0, 127.0, 127)),
                ModTarget::Param { insert, id } => edit.plugin.as_ref().and_then(|plugin| {
                    let bank = match insert {
                        None => chain.handle.shared().controls(edit.track, plugin),
                        Some(insert) => chain
                            .handle
                            .shared()
                            .insert_controls(insert)
                            .filter(|b| &b.plugin == plugin),
                    }?;
                    bank.get(id)
                        .filter(|p| p.automatable)
                        .map(|p| (p.min, p.max, p.steps))
                }),
            };
            if let Some((min, max, steps)) = bounds {
                crate::ui::modulators::shape_controls(ui, &mut edit.value);
                for (id, label, value) in [
                    ("modulator.minimum", "Minimum", &mut edit.value.min),
                    ("modulator.maximum", "Maximum", &mut edit.value.max),
                ] {
                    let mut slider = egui::Slider::new(value, min..=max).text(label);
                    if steps > 0 && max > min {
                        slider = slider.step_by((max - min) / f64::from(steps));
                    }
                    identify(&ui.add(slider), id, label);
                }
                let valid = edit.value.check(edit.target).is_ok() && saved != Some(&edit.value);
                if ui
                    .add_enabled_ui(valid, |ui| {
                        kit::button(ui, "modulator.apply", "Set modulator")
                    })
                    .inner
                    .clicked()
                {
                    super::submit(
                        chain.handle,
                        Some(crate::ui::next::devices::modulation(
                            edit.track,
                            edit.target,
                            &edit.name,
                            Some(edit.value.clone()),
                        )),
                    );
                    applied = true;
                }
            } else {
                ui.label("The plugin parameter is unavailable.");
            }
            if saved.is_some() && kit::button(ui, "modulator.remove", "Remove modulator").clicked()
            {
                super::submit(
                    chain.handle,
                    Some(crate::ui::next::devices::modulation(
                        edit.track,
                        edit.target,
                        &edit.name,
                        None,
                    )),
                );
                applied = true;
            }
        });
    if !open || applied {
        *draft = None;
    }
}
