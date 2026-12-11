//! Enumerate and switch outputs off the event thread; the engine owns the handoff.
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use crate::{
    api::EngineApi,
    engine::device::{self, Audio, AudioSettings, DeviceInfo, Switched},
    ui::{
        next::{kit, tokens},
        probe,
    },
};
use egui::{DragValue, ScrollArea, Ui};

enum Update {
    Outputs(Vec<DeviceInfo>),
    Switched(Switched),
}

#[derive(Default)]
pub(super) struct Setup {
    draft: Draft,
    outputs: Vec<DeviceInfo>,
    job: Option<JoinHandle<Result<Update, String>>>,
    message: String,
}

#[derive(Clone, Default)]
struct Draft {
    settings: AudioSettings,
    saved: AudioSettings,
    revision: Option<u64>,
}

impl Draft {
    fn sync(&mut self, audio: &Audio, dir: &Path) {
        let revision = audio.settings_revision();
        if self.revision == Some(revision) {
            return;
        }
        let saved = device::load_settings(dir);
        // Keep only fields the user is still editing. An API switch may have changed the others.
        if self.settings.audio_device == self.saved.audio_device {
            self.settings.audio_device.clone_from(&saved.audio_device);
        }
        if self.settings.frames == self.saved.frames {
            self.settings.frames = saved.frames;
        }
        self.saved = saved;
        self.revision = Some(revision);
    }

    fn applied(&mut self) {
        // A later API switch may already have superseded the submitted draft.
        self.saved.clone_from(&self.settings);
        self.revision = None;
    }
}

impl Setup {
    fn refresh(&mut self) {
        self.message = "Looking for audio outputs…".into();
        self.job = Some(thread::spawn(|| Ok(Update::Outputs(device::devices()))));
    }

    fn apply(&mut self, audio: Audio, dir: PathBuf) {
        let mut draft = self.draft.clone();
        self.message = "Changing audio output…".into();
        self.job = Some(thread::spawn(move || {
            audio
                .switch_with(&dir, || {
                    draft.sync(&audio, &dir);
                    (draft.settings.audio_device, draft.settings.frames)
                })
                .map(Update::Switched)
        }));
    }

    pub(super) fn show(&mut self, ui: &mut Ui, engine: &EngineApi) {
        let active = engine.audio.info();
        let playing = active.as_ref().map_or_else(
            || "Audio is off".to_owned(),
            |info| {
                let frames = info.frames.map_or_else(|| "auto".into(), |n| n.to_string());
                format!(
                    "{} · {} Hz · {frames} frames",
                    info.device.name, info.sample_rate
                )
            },
        );
        super::card(ui, |ui| {
            ui.heading("Audio output");
            probe::identify(&ui.monospace(playing), "studio.audio.playing");
        });

        if self.draft.revision.is_none() && self.job.is_none() {
            self.refresh();
        }
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            match self.job.take().unwrap().join() {
                Ok(Ok(Update::Outputs(mut outputs))) => {
                    // The running output remains visible beside the system-default choice.
                    outputs.sort_by_key(|d| !active.as_ref().is_some_and(|a| a.device.id == d.id));
                    self.outputs = outputs;
                    self.message.clear();
                }
                Ok(Ok(Update::Switched(Switched::Now { audio }))) => {
                    self.draft.applied();
                    self.message = format!("Playing on {}", audio.device.name);
                }
                Ok(Ok(Update::Switched(Switched::NextStart { why }))) => {
                    self.draft.applied();
                    self.message = format!("Saved for next start. {why}");
                }
                Ok(Err(why)) => self.message = why,
                Err(_) => self.message = "Audio setup worker stopped".into(),
            }
        }

        self.draft.sync(&engine.audio, &engine.data_dir);
        ui.add_enabled_ui(self.job.is_none(), |ui| {
            let settings = &mut self.draft.settings;
            super::pair(
                ui,
                |ui| {
                    probe::identify(&ui.heading("Preferred output"), "studio.audio.output");
                    ScrollArea::vertical()
                        .id_salt("studio.outputs")
                        .max_height(tokens::BUTTON_HEIGHT * 4.0)
                        .show(ui, |ui| {
                            if kit::pill(
                                ui,
                                "studio.audio.output.default",
                                "System default",
                                settings.audio_device.is_none(),
                            )
                            .clicked()
                            {
                                settings.audio_device = None;
                            }
                            for d in &self.outputs {
                                let selected = settings
                                    .audio_device
                                    .as_ref()
                                    .is_some_and(|id| device::names_device(d, id));
                                if kit::pill(
                                    ui,
                                    &format!("studio.audio.output.{}", d.id),
                                    &d.name,
                                    selected,
                                )
                                .on_hover_text(&d.id)
                                .clicked()
                                {
                                    settings.audio_device = Some(d.id.clone());
                                }
                            }
                        });
                    if let Some(id) = &settings.audio_device
                        && self.job.is_none()
                        && !self.outputs.iter().any(|d| device::names_device(d, id))
                    {
                        ui.label(format!("Saved output unavailable: {id}"));
                    }
                },
                |ui| {
                    ui.heading("Buffer size");
                    let mut automatic = settings.frames.is_none();
                    if probe::identified(
                        ui.checkbox(&mut automatic, "Automatic buffer size"),
                        "studio.audio.auto-frames",
                    )
                    .changed()
                    {
                        settings.frames = if automatic {
                            None
                        } else {
                            Some(
                                active
                                    .as_ref()
                                    .and_then(|a| a.frames)
                                    .unwrap_or(device::DEFAULT_FRAMES),
                            )
                        };
                    }
                    if let Some(frames) = &mut settings.frames {
                        ui.horizontal(|ui| {
                            ui.label("Frames per callback");
                            let field = ui.add(DragValue::new(frames).range(device::FRAMES));
                            probe::identify(
                                &field.accessible_name("Frames per callback"),
                                "studio.audio.frames",
                            );
                        });
                    }
                },
            );
            let (apply, refresh) = ui
                .horizontal_wrapped(|ui| {
                    (
                        kit::button(ui, "studio.audio.apply", "Apply output").clicked(),
                        kit::button(ui, "studio.audio.refresh", "Refresh outputs").clicked(),
                    )
                })
                .inner;
            if apply {
                self.apply(engine.audio.clone(), engine.data_dir.clone());
            } else if refresh {
                self.draft.revision = None;
                self.refresh();
            }
        });
        if !self.message.is_empty() {
            probe::identify(&ui.label(&self.message), "studio.audio.status");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_applies_its_buffer_edit_after_an_in_flight_api_output_switch() {
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;

        let dir =
            std::env::temp_dir().join(format!("km-studio-audio-queue-{}", std::process::id()));
        let audio = Audio::default();
        audio.switch(Some("A"), Some(256), &dir).unwrap();
        let mut studio = Setup::default();
        studio.draft.sync(&audio, &dir);

        // The API is inside the switch lock but has not saved B yet.
        let (locked, preparing) = sync_channel(0);
        let (submitted, proceed) = sync_channel(0);
        thread::scope(|scope| {
            let api_audio = &audio;
            let api_dir = &dir;
            let api = scope.spawn(move || {
                api_audio
                    .switch_with(api_dir, || {
                        locked.send(()).unwrap();
                        proceed.recv_timeout(Duration::from_secs(5)).unwrap();
                        (Some("B".into()), Some(512))
                    })
                    .unwrap()
            });
            preparing.recv_timeout(Duration::from_secs(5)).unwrap();
            studio.draft.sync(&audio, &dir);
            assert_eq!(studio.draft.settings.audio_device.as_deref(), Some("A"));
            assert_eq!(studio.draft.settings.frames, Some(256));
            studio.draft.settings.frames = Some(128);
            studio.apply(audio.clone(), dir.clone());
            submitted.send(()).unwrap();
            api.join().unwrap();
            studio.job.take().unwrap().join().unwrap().unwrap();
        });
        let saved = device::load_settings(&dir);
        assert_eq!(saved.audio_device.as_deref(), Some("B"));
        assert_eq!(saved.frames, Some(128));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_draft_follows_external_audio_switches_and_keeps_unapplied_fields() {
        let dir =
            std::env::temp_dir().join(format!("km-studio-audio-draft-{}", std::process::id()));
        let audio = Audio::default();
        audio.switch(Some("first"), Some(256), &dir).unwrap();
        let mut draft = Draft::default();
        draft.sync(&audio, &dir);
        assert_eq!(draft.settings.audio_device.as_deref(), Some("first"));
        assert_eq!(draft.settings.frames, Some(256));

        audio.switch(Some("second"), Some(512), &dir).unwrap();
        draft.sync(&audio, &dir);
        assert_eq!(draft.settings.audio_device.as_deref(), Some("second"));
        assert_eq!(draft.settings.frames, Some(512));

        draft.settings.frames = Some(128);
        audio.switch(None, Some(64), &dir).unwrap();
        draft.sync(&audio, &dir);
        assert_eq!(
            draft.settings.audio_device, None,
            "follow the external system-default choice"
        );
        assert_eq!(
            draft.settings.frames,
            Some(128),
            "preserve the user's buffer edit"
        );
        draft.settings.audio_device = Some("third".into());
        audio.switch(Some("fourth"), None, &dir).unwrap();
        draft.sync(&audio, &dir);
        assert_eq!(
            draft.settings.audio_device.as_deref(),
            Some("third"),
            "preserve a pending output choice"
        );

        audio
            .switch(
                draft.settings.audio_device.as_deref(),
                draft.settings.frames,
                &dir,
            )
            .unwrap();
        // Another client saves after the worker succeeds, before Studio observes completion.
        audio.switch(Some("last"), None, &dir).unwrap();
        draft.applied();
        draft.sync(&audio, &dir);
        assert_eq!(draft.settings.audio_device.as_deref(), Some("last"));
        assert_eq!(draft.settings.frames, None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
