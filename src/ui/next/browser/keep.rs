//! Keep a patch from the same instrument the user started naming.
use super::{Browser, Icon, Job, detail::Details, kit, probe};
use crate::{
    agent::sounds::{Sound, Sounds},
    model::{Instrument, Track, mixer::InsertInstance},
};
use egui::Ui;

pub(super) struct SoundDraft {
    instance: InsertInstance,
    open: bool,
    name: String,
    tags: String,
}

impl Browser {
    // Discard a replaced instrument's draft before reserving space for its fields.
    pub(super) fn keep_open(&mut self, track: Option<&Track>) -> bool {
        self.save = self.save.take().filter(|draft| {
            track
                .and_then(|t| t.instrument.as_ref())
                .is_some_and(|i| i.instance() == draft.instance)
        });
        self.save.as_ref().is_some_and(|draft| draft.open)
    }

    pub(super) fn keep_button(&mut self, ui: &mut Ui, epoch: u64, instrument: &Instrument) {
        let instance = instrument.instance();
        let open = self
            .save
            .as_ref()
            .is_some_and(|d| d.instance == instance && d.open);
        let form = kit::icon_button(
            ui,
            "browser.save.form",
            "Keep sound…",
            Icon::LibraryAdd,
            open,
        );
        if kit::clicked_on(&form, (epoch, instance.clone(), open)) {
            if let Some(draft) = self.save.as_mut().filter(|d| d.instance == instance) {
                draft.open = !open;
            } else {
                self.save = Some(SoundDraft {
                    instance,
                    open: true,
                    name: String::new(),
                    tags: String::new(),
                });
            }
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn keep_form(
        &mut self,
        ui: &mut Ui,
        details: &Details<'_>,
        track: &Track,
        busy: bool,
    ) {
        let Some(draft) = &mut self.save else { return };
        // The destination chooser above the fields can change the track in this frame.
        let Some(instrument) = track
            .instrument
            .as_ref()
            .filter(|i| i.instance() == draft.instance)
        else {
            self.save = None;
            return;
        };
        for (id, name, value) in [
            ("browser.save.name", "Sound name", &mut draft.name),
            (
                "browser.save.tags",
                "Tags, separated by commas",
                &mut draft.tags,
            ),
        ] {
            let response = ui
                .add(
                    egui::TextEdit::singleline(value)
                        .id_salt(id)
                        .hint_text(name)
                        .desired_width(ui.available_width()),
                )
                .accessible_name(name);
            probe::identify(&response, id);
        }
        let keep = ui
            .add_enabled_ui(
                !busy && !draft.name.trim().is_empty() && details.engine.supervisor.is_some(),
                |ui| kit::button(ui, "browser.save", "Keep sound"),
            )
            .inner;
        if !kit::clicked_on(&keep, (details.view.epoch(), draft.instance.clone())) {
            return;
        }
        let sound = Sound {
            name: draft.name.trim().into(),
            plugin: instrument.plugin.clone(),
            role: format!("{:?}", track.role).to_lowercase(),
            author: "you".into(),
            tags: draft
                .tags
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        };
        let instance = draft.instance.clone();
        let track = track.id;
        let Some(supervisor) = details.engine.supervisor.clone() else {
            return;
        };
        let (handle, home, epoch) = (
            details.handle.clone(),
            details.engine.data_dir.clone(),
            details.view.epoch(),
        );
        self.operation = Some(Job::spawn("keep sound", move || {
            let bytes =
                supervisor.instrument_state(track, &sound.plugin, Some((epoch, &instance)))?;
            let view = handle.view();
            if view.epoch() != epoch
                || view
                    .session
                    .project
                    .instrument(track)
                    .is_none_or(|i| i.instance() != instance)
            {
                return Err("The instrument changed before the sound could be kept.".into());
            }
            Sounds::at(&home).save(&sound, &bytes)?;
            Ok(format!("Kept {}", sound.name))
        }));
    }
}
