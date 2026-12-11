//! Enumerate and switch outputs off the event thread; the engine owns the handoff.
use std::thread::{self, JoinHandle};

use crate::{
    api::EngineApi,
    engine::device::{self, AudioSettings, DeviceInfo, Switched},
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
    settings: Option<AudioSettings>,
    outputs: Vec<DeviceInfo>,
    job: Option<JoinHandle<Result<Update, String>>>,
    message: String,
}

impl Setup {
    fn refresh(&mut self) {
        self.message = "Looking for audio outputs…".into();
        self.job = Some(thread::spawn(|| Ok(Update::Outputs(device::devices()))));
    }

    pub(super) fn show(&mut self, ui: &mut Ui, engine: &EngineApi) {
        ui.heading("Audio output");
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
        probe::identify(&ui.label(playing), "studio.audio.playing");

        if self.settings.is_none() {
            self.settings = Some(device::load_settings(&engine.data_dir));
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
                    self.message = format!("Playing on {}", audio.device.name);
                }
                Ok(Ok(Update::Switched(Switched::NextStart { why }))) => {
                    self.message = format!("Saved for next start. {why}");
                }
                Ok(Err(why)) => self.message = why,
                Err(_) => self.message = "Audio setup worker stopped".into(),
            }
        }

        ui.add_enabled_ui(self.job.is_none(), |ui| {
            let settings = self.settings.as_mut().unwrap();
            probe::identify(&ui.label("Preferred output"), "studio.audio.output");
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
            let (apply, refresh) = ui
                .horizontal_wrapped(|ui| {
                    (
                        kit::button(ui, "studio.audio.apply", "Apply output").clicked(),
                        kit::button(ui, "studio.audio.refresh", "Refresh outputs").clicked(),
                    )
                })
                .inner;
            if apply {
                let audio = engine.audio.clone();
                let dir = engine.data_dir.clone();
                let wanted = settings.audio_device.clone();
                let frames = settings.frames;
                self.message = "Changing audio output…".into();
                self.job = Some(thread::spawn(move || {
                    audio
                        .switch(wanted.as_deref(), frames, &dir)
                        .map(Update::Switched)
                }));
            } else if refresh {
                self.refresh();
            }
        });
        if !self.message.is_empty() {
            probe::identify(&ui.label(&self.message), "studio.audio.status");
        }
    }
}
