use super::{Chain, Device, Place, identify, kit};
use crate::model::{ModTarget, Modulator, Project, Track, TrackId};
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
    /// The draft as taken from the project; while `value` still equals it, the draft is clean.
    taken: Modulator,
    /// The saved modulator when the draft was last compared, once the window has shown it.
    seen: Option<Option<Modulator>>,
}

impl Edit {
    fn cc_value(project: &Project, track: TrackId, target: ModTarget) -> Modulator {
        project
            .modulators
            .iter()
            .find(|m| m.track == track && m.target == target)
            .map(|m| m.modulator.clone())
            .unwrap_or_else(|| Modulator {
                min: 0.0,
                max: 127.0,
                ..Default::default()
            })
    }
    pub(super) fn cc(track: &Track, project: &Project) -> Self {
        let target = ModTarget::Cc { controller: 1 };
        let m = Self::cc_value(project, track.id, target);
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
            taken: value.clone(),
            seen: None,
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
            taken: value.clone(),
            seen: None,
            value,
        }
    }

    /// Return whether the editor still has a saved modulator or a draft to edit.
    fn refresh(&mut self, saved: Option<&Modulator>) -> bool {
        let seen = self.seen.get_or_insert_with(|| saved.cloned());
        if seen.as_ref() != saved {
            if self.value == self.taken {
                let Some(now) = saved else { return false };
                self.value = now.clone();
                self.taken = now.clone();
            }
            *seen = saved.cloned();
        }
        true
    }

    /// Start again from what is saved for a newly chosen target.
    fn retarget(&mut self, value: Modulator) {
        self.taken = value.clone();
        self.value = value;
        self.seen = None;
    }
}

fn commit(chain: &Chain<'_>, edit: &Edit, value: Option<Modulator>) {
    let tx = crate::ui::next::devices::modulation(edit.track, edit.target, &edit.name, value)
        .transaction();
    if let ModTarget::Param { insert, .. } = edit.target {
        drop(chain.handle.submit_device_edit(
            chain.view.epoch(),
            edit.track,
            insert,
            edit.plugin.clone(),
            tx,
        ));
    } else {
        drop(chain.handle.submit(tx));
    }
}

pub(super) fn show(ui: &Ui, chain: &Chain<'_>, draft: &mut Option<Edit>) {
    let Some(edit) = draft else {
        return;
    };
    if edit.track != chain.track.id
        || matches!(edit.target,ModTarget::Param { insert,.. } if chain.track.parameter_plugin(insert)!=edit.plugin.as_deref())
    {
        *draft = None;
        return;
    }
    let saved = chain
        .view
        .session
        .project
        .modulators
        .iter()
        .find(|m| m.track == edit.track && m.target == edit.target)
        .map(|m| &m.modulator);
    if !edit.refresh(saved) {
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
                        edit.retarget(Edit::cc_value(
                            &chain.view.session.project,
                            edit.track,
                            edit.target,
                        ));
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
                    commit(chain, edit, Some(edit.value.clone()));
                    applied = true;
                }
            } else {
                ui.label("The plugin parameter is unavailable.");
            }
            if saved.is_some() && kit::button(ui, "modulator.remove", "Remove modulator").clicked()
            {
                commit(chain, edit, None);
                applied = true;
            }
        });
    if !open || applied {
        *draft = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::Session,
        conductor,
        model::{Instrument, Modulation, Role, modulation::Shape},
    };
    #[test]
    fn opening_the_cc_picker_preserves_the_saved_shape_and_range() {
        let t = Track::new(TrackId(3), "Keys".into(), Role::Other);
        let mut project = Project::default();
        let saved = Modulator {
            shape: Shape::Triangle,
            min: 24.0,
            max: 102.0,
            ..Default::default()
        };
        project.modulators.push(Modulation {
            track: t.id,
            target: ModTarget::Cc { controller: 1 },
            modulator: saved.clone(),
        });
        assert_eq!(Edit::cc(&t, &project).value, saved);
        assert_eq!(
            Edit::cc_value(&project, t.id, ModTarget::Cc { controller: 2 }).max,
            127.0
        );
    }

    #[test]
    fn a_clean_draft_follows_another_writer_and_an_edited_one_stays() {
        let t = Track::new(TrackId(0), "Keys".into(), Role::Other);
        let saved = Modulator::default();
        let mut edit = Edit::saved(&t, ModTarget::Cc { controller: 1 }, "CC".into(), saved);
        edit.refresh(Some(&Modulator::default()));
        let theirs = Modulator {
            min: 0.25,
            ..Default::default()
        };
        edit.refresh(Some(&theirs));
        assert_eq!(
            edit.value, theirs,
            "a clean draft takes the new saved value"
        );
        edit.value.max = 0.5;
        let again = Modulator {
            min: 0.75,
            ..Default::default()
        };
        edit.refresh(Some(&again));
        assert_eq!(edit.value.max, 0.5, "the user's edit is kept");
        assert_eq!(edit.value.min, 0.25);
        assert!(edit.refresh(None));
        assert_eq!(
            edit.value.max, 0.5,
            "a removal leaves the draft to apply again"
        );
    }

    #[test]
    fn removing_a_saved_modulator_closes_only_its_clean_editor() {
        let track = Track::new(TrackId(0), "Keys".into(), Role::Other);
        let mut edit = Edit::cc(&track, &Project::default());
        assert!(
            edit.refresh(None),
            "a new unsaved modulator can still be edited"
        );
        let saved = Modulator {
            min: 12.0,
            max: 100.0,
            ..Default::default()
        };
        assert!(edit.refresh(Some(&saved)));
        assert_eq!(edit.value, saved);
        assert!(
            !edit.refresh(None),
            "a deleted clean modulator has no draft to apply"
        );
    }

    #[test]
    fn stale_remove_cannot_edit_the_new_plugins_modulator() {
        let mut t = Track::new(TrackId(0), "Keys".into(), Role::Other);
        t.instrument = Some(Instrument {
            plugin: "B".into(),
            params: Default::default(),
        });
        let target = ModTarget::Param {
            insert: None,
            id: 7,
        };
        let mut session = Session::default();
        session.project.modulators.push(Modulation {
            track: t.id,
            target,
            modulator: Modulator::default(),
        });
        session.project.tracks.push(t.into());
        session.project.next_id = 1;
        let (handle, _clock, _) = conductor::spawn(session, Box::new(|_| true));
        let remove = |expected| {
            let tx = crate::ui::next::devices::modulation(TrackId(0), target, "level", None)
                .transaction();
            handle
                .submit_device_edit(0, TrackId(0), None, Some(String::from(expected)), tx)
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        };
        assert!(remove("A").is_err());
        assert_eq!(handle.view().session.project.modulators.len(), 1);
        remove("B").unwrap();
        assert!(handle.view().session.project.modulators.is_empty());
    }
}
