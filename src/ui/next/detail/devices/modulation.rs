use super::{Chain, Device, Place, identify, kit};
use crate::model::{ModTarget, Modulator, Project, Track, TrackId, mixer::InsertInstance};
use egui::Ui;
use std::sync::Arc;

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

/// A reopened slot can have the same number and plugin but a different sound.
#[derive(Clone)]
pub(super) struct Owner {
    track: Arc<()>,
    device: Option<InsertInstance>,
}

impl Owner {
    pub(super) fn of(track: &Track, target: ModTarget) -> Self {
        let device = match target {
            ModTarget::Cc { .. } => None,
            ModTarget::Param { insert: None, .. } => {
                track.instrument.as_ref().map(|d| d.instance())
            }
            ModTarget::Param {
                insert: Some(id), ..
            } => track
                .inserts
                .iter()
                .find(|i| i.id == id)
                .map(|d| d.instance()),
        };
        Self {
            track: track.allocation.clone(),
            device,
        }
    }

    fn matches(&self, track: &Track, target: ModTarget, plugin: Option<&str>) -> bool {
        *self == Self::of(track, target)
            && match target {
                ModTarget::Cc { .. } => true,
                ModTarget::Param { insert, .. } => track.parameter_plugin(insert) == plugin,
            }
    }
}

impl PartialEq for Owner {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.track, &other.track) && self.device == other.device
    }
}

pub(super) struct Edit {
    track: TrackId,
    owner: Owner,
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
    pub(super) fn cc(track: &Track, project: &Project, controller: u8) -> Self {
        let target = ModTarget::Cc { controller };
        let saved = project
            .modulators
            .iter()
            .find(|m| m.track == track.id && m.target == target)
            .map(|m| m.modulator.clone());
        let value = saved.clone().unwrap_or_else(|| Modulator {
            min: 0.0,
            max: 127.0,
            ..Default::default()
        });
        Self {
            cc_picker: true,
            seen: Some(saved),
            ..Self::saved(track, target, "MIDI CC".into(), value)
        }
    }
    pub(super) fn saved(track: &Track, target: ModTarget, name: String, value: Modulator) -> Self {
        Self {
            track: track.id,
            owner: Owner::of(track, target),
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
        track: &Track,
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
            plugin: Some(device.plugin.clone()),
            ..Self::saved(track, ModTarget::Param { insert, id }, name, value)
        }
    }

    // A clean draft can follow an outside edit while a button is held.
    // The press belongs to the saved settings and draft it displayed.
    fn clicked(&self, action: &egui::Response, epoch: u64) -> bool {
        kit::clicked_on(
            action,
            (
                epoch,
                self.owner.clone(),
                self.target,
                self.seen.clone(),
                self.value.clone(),
            ),
        )
    }

    /// Validate the device and the last settings actually displayed, even for
    /// a removal from an offline slot or a controller on a recreated track.
    fn guard(&self) -> impl Fn(&Project) -> bool + use<> {
        let (id, target, owner) = (self.track, self.target, self.owner.clone());
        let plugin = self.plugin.clone();
        let saved = self.seen.clone().flatten();
        move |project| {
            project
                .track(id)
                .is_some_and(|track| owner.matches(track, target, plugin.as_deref()))
                && project
                    .modulators
                    .iter()
                    .find(|m| m.track == id && m.target == target)
                    .map(|m| &m.modulator)
                    == saved.as_ref()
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
}

fn commit(chain: &Chain<'_>, edit: &Edit, value: Option<Modulator>) {
    let tx = crate::ui::next::devices::modulation(edit.track, edit.target, &edit.name, value)
        .transaction();
    drop(chain.handle.submit_checked(
        chain.view.epoch(),
        tx,
        "The modulation target changed",
        edit.guard(),
    ));
}

pub(super) fn show(ui: &Ui, chain: &Chain<'_>, draft: &mut Option<Edit>) {
    let Some(edit) = draft else {
        return;
    };
    if edit.track != chain.track.id
        || !edit
            .owner
            .matches(chain.track, edit.target, edit.plugin.as_deref())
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
                        *edit = Edit::cc(chain.track, &chain.view.session.project, *controller);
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
                let apply = ui
                    .add_enabled_ui(valid, |ui| {
                        kit::button(ui, "modulator.apply", "Set modulator")
                    })
                    .inner;
                if edit.clicked(&apply, chain.view.epoch()) {
                    commit(chain, edit, Some(edit.value.clone()));
                    applied = true;
                }
            } else {
                ui.label("The plugin parameter is unavailable.");
            }
            if saved.is_some()
                && edit.clicked(
                    &kit::button(ui, "modulator.remove", "Remove modulator"),
                    chain.view.epoch(),
                )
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
        let mut edit = Edit::cc(&t, &project, 1);
        assert_eq!(edit.value, saved);
        assert!(
            !edit.refresh(None),
            "a removal before the next frame closes the new selection"
        );
        assert_eq!(Edit::cc(&t, &project, 2).value.max, 127.0);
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
        let mut edit = Edit::cc(&track, &Project::default(), 1);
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
    fn a_replacement_or_a_late_modulation_change_refuses_the_pending_edit() {
        let mut track = Track::new(TrackId(0), "Bass".into(), Role::Other);
        track.instrument = Some(Instrument::new("A".into()));
        let target = ModTarget::Param {
            insert: None,
            id: 1,
        };
        let mut edit = Edit::saved(&track, target, "gain".into(), Modulator::default());
        edit.plugin = Some("A".into());
        assert!(edit.refresh(None));
        let guard = edit.guard();
        let mut project = Project::default();
        track.name = "Lead".into();
        project.tracks.push(track.clone().into());
        assert!(guard(&project));
        project.modulators.push(Modulation {
            track: track.id,
            target,
            modulator: Modulator::default(),
        });
        assert!(!guard(&project));
        assert!(edit.refresh(Some(&project.modulators[0].modulator)));
        let remove = edit.guard();
        assert!(remove(&project));
        track.instrument = Some(Instrument::new("A".into()));
        project.tracks[0] = track.into();
        assert!(!remove(&project));
    }

    #[test]
    fn stale_remove_cannot_edit_the_new_plugins_modulator() {
        let mut t = Track::new(TrackId(0), "Keys".into(), Role::Other);
        t.instrument = Some(Instrument::new("B".into()));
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
