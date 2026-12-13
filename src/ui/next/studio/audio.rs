//! Output changes are serialized with the API. Driver probes stay off the event thread.
mod history;
mod plugins;

use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use crate::{
    api::EngineApi,
    engine::device::{self, Audio, AudioSettings, DeviceInfo, Rates, Switched},
    ui::{
        next::{kit, kit::icon::Icon, tokens},
        probe,
    },
};
use egui::{ComboBox, Slider, Ui};

enum Update {
    Outputs(Vec<DeviceInfo>, Vec<u16>),
    Rates(Option<String>, Result<Rates, String>),
    Switched(Switched),
}

#[derive(Default)]
pub(super) struct Setup {
    draft: Draft,
    outputs: Vec<DeviceInfo>,
    rates: Option<(Option<String>, Result<Rates, String>)>,
    cores: Vec<u16>,
    pub(super) history: history::History,
    plugins: plugins::Plugins,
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
    /// Only overlay fields the user actually edited. Device and rate are a pair.
    fn overlay(&self, current: &mut AudioSettings) {
        let changes = &self.settings;
        if changes.audio_device != self.saved.audio_device {
            current.audio_device.clone_from(&changes.audio_device);
            current.sample_rate = changes.sample_rate;
        } else if current.audio_device == self.saved.audio_device
            && changes.sample_rate != self.saved.sample_rate
        {
            current.sample_rate = changes.sample_rate;
        }
        if changes.frames != self.saved.frames {
            current.frames = changes.frames;
        }
        if changes.parallel_chains != self.saved.parallel_chains
            || changes.chain_cores != self.saved.chain_cores
        {
            current.parallel_chains = changes.parallel_chains;
            current.chain_cores.clone_from(&changes.chain_cores);
        }
    }

    fn sync(&mut self, audio: &Audio, dir: &Path) {
        let revision = audio.settings_revision();
        if self.revision == Some(revision) {
            return;
        }
        let saved = device::load_settings(dir);
        let mut current = saved.clone();
        self.overlay(&mut current);
        self.settings = current;
        self.saved = saved;
        self.revision = Some(revision);
    }

    fn applied(&mut self) {
        self.saved.clone_from(&self.settings);
        self.revision = None;
    }
}

impl Setup {
    fn refresh(&mut self) {
        let cpu = self.draft.settings.audio_cpu;
        self.rates = None;
        self.job = Some(thread::spawn(move || {
            Ok(Update::Outputs(
                device::devices(),
                device::chain_cores(cpu.or_else(device::default_cpu)),
            ))
        }));
    }

    fn apply(&mut self, audio: Audio, dir: PathBuf) {
        let draft = self.draft.clone();
        self.message = "Changing audio settings…".into();
        self.job = Some(thread::spawn(move || {
            audio
                .switch_with(&dir, |current| draft.overlay(current))
                .map(Update::Switched)
        }));
    }

    fn poll(&mut self, engine: &EngineApi) {
        let initial = self.draft.revision.is_none();
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            match self.job.take().unwrap().join() {
                Ok(Ok(Update::Outputs(mut outputs, cores))) => {
                    let active = engine.audio.info();
                    outputs.sort_by_key(|d| !active.as_ref().is_some_and(|a| a.device.id == d.id));
                    self.outputs = outputs;
                    self.cores = cores;
                }
                Ok(Ok(Update::Rates(device, rates))) => self.rates = Some((device, rates)),
                Ok(Ok(Update::Switched(result))) => {
                    self.draft.applied();
                    self.message = match result {
                        Switched::Now { .. } => String::new(),
                        Switched::NextStart { why } => format!("Saved for next start. {why}"),
                    };
                }
                Ok(Err(why)) => {
                    self.draft.revision = None;
                    self.message = why;
                }
                Err(_) => self.message = "Audio setup worker stopped".into(),
            }
        }
        self.draft.sync(&engine.audio, &engine.data_dir);
        if initial {
            self.refresh();
        } else if self.job.is_none()
            && self
                .rates
                .as_ref()
                .is_none_or(|(id, _)| *id != self.draft.settings.audio_device)
        {
            let device = self.draft.settings.audio_device.clone();
            self.rates = None;
            self.job = Some(thread::spawn(move || {
                let rates = device::rates(device.as_deref());
                Ok(Update::Rates(device, rates))
            }));
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, engine: &EngineApi) {
        self.poll(engine);
        let idle = self.job.is_none();
        let settings = &mut self.draft.settings;
        let rates = self.rates.as_ref().map(|(_, r)| r);
        let mut apply = false;
        let mut refresh = false;
        super::pair(
            ui,
            tokens::AUDIO_CARD_WIDTH,
            |ui| {
                ui.add_enabled_ui(idle, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading("Output");
                        refresh = kit::icon_action(
                            ui,
                            "studio.audio.refresh",
                            "Refresh outputs",
                            Icon::Refresh,
                        )
                        .clicked();
                    });
                    select_output(ui, settings, &self.outputs);
                    let playing = engine.audio.info().map_or_else(
                        || "Audio is off".to_owned(),
                        |info| {
                            let frames =
                                info.frames.map_or_else(|| "auto".into(), |n| n.to_string());
                            format!(
                                "{} · {} Hz · {frames} frames",
                                info.device.name, info.sample_rate
                            )
                        },
                    );
                    probe::identify(&ui.weak(playing), "studio.audio.playing");
                    let available = match rates {
                        Some(Ok(r)) => Some(r),
                        Some(Err(e)) => {
                            ui.colored_label(tokens::METER_HOT, e);
                            None
                        }
                        None => {
                            ui.weak("Checking output…");
                            None
                        }
                    };
                    if let Some(r) = available {
                        rate_control(ui, settings, r);
                    }
                    buffer(ui, settings, available);
                    apply = kit::button(ui, "studio.audio.apply", "Apply settings").clicked();
                });
                if !self.message.is_empty() {
                    probe::identify(&ui.label(&self.message), "studio.audio.message");
                }
            },
            |ui| self.history.show(ui, engine),
        );
        super::pair(
            ui,
            tokens::AUDIO_CARD_WIDTH,
            |ui| {
                ui.add_enabled_ui(idle, |ui| parallel(ui, settings, &self.cores, engine));
            },
            |ui| self.plugins.show(ui, engine),
        );
        if refresh {
            self.refresh();
        }
        if apply {
            self.apply(engine.audio.clone(), engine.data_dir.clone());
        }
    }
}

fn select_output(ui: &mut Ui, settings: &mut AudioSettings, outputs: &[DeviceInfo]) {
    let selected = settings
        .audio_device
        .as_ref()
        .map(|id| outputs.iter().find(|d| device::names_device(d, id)));
    let name = match selected {
        None => "System default".to_string(),
        Some(Some(d)) => d.name.clone(),
        Some(None) => format!(
            "Unavailable · {}",
            settings.audio_device.as_deref().unwrap()
        ),
    };
    let before = settings.audio_device.clone();
    let choice = ComboBox::from_id_salt("studio.outputs")
        .width(ui.available_width())
        .selected_text(&name)
        .show_ui(ui, |ui| {
            let mut item = |id: &str, label: &str, active: bool| {
                let r = ui.selectable_label(active, label);
                probe::identify(&r, &format!("studio.audio.output.{id}"));
                if r.clicked() {
                    ui.close();
                    true
                } else {
                    false
                }
            };
            if item("default", "System default", before.is_none()) {
                settings.audio_device = None;
            }
            for d in outputs {
                if item(
                    &d.id,
                    &d.name,
                    before
                        .as_ref()
                        .is_some_and(|id| device::names_device(d, id)),
                ) {
                    settings.audio_device = Some(d.id.clone());
                }
            }
        });
    probe::identify(
        &choice.response.accessible_name(name),
        "studio.audio.output",
    );
    if settings.audio_device != before {
        settings.sample_rate = None;
    }
}

fn rate_control(ui: &mut Ui, settings: &mut AudioSettings, rates: &Rates) {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        ui.label("Sample rate");
        if kit::pill(
            ui,
            "studio.audio.rate.auto",
            "Auto",
            settings.sample_rate.is_none(),
        )
        .on_hover_text(format!("{} Hz", rates.default))
        .clicked()
        {
            settings.sample_rate = None;
        }
        for &rate in &rates.choices {
            let id = format!("studio.audio.rate.{rate}");
            let label = (rate as f64 / 1000.0).to_string();
            if kit::pill(ui, &id, &label, settings.sample_rate == Some(rate)).clicked() {
                settings.sample_rate = Some(rate);
            }
        }
        ui.weak("kHz");
    });
    if let Some(rate) = settings.sample_rate.filter(|r| !rates.choices.contains(r)) {
        ui.colored_label(
            tokens::METER_HOT,
            format!("Saved rate {rate} Hz is unavailable"),
        );
    }
}

fn buffer(ui: &mut Ui, settings: &mut AudioSettings, rates: Option<&Rates>) {
    let automatic = rates.map_or(device::DEFAULT_FRAMES, |r| {
        device::default_frames(&r.device)
    });
    let frames = settings.frames.unwrap_or(automatic);
    let mut auto = settings.frames.is_none();
    ui.horizontal_wrapped(|ui| {
        ui.label("Buffer");
        if kit::toggle(
            ui,
            "studio.audio.auto-frames",
            "Automatic buffer size",
            &mut auto,
        )
        .changed()
        {
            settings.frames = (!auto).then_some(frames);
        }
        ui.weak("Auto");
        const SIZES: [u32; 8] = [16, 32, 64, 128, 256, 512, 1024, 2048];
        // An arbitrary API frame count stays exact until the slider moves.
        let mut step = SIZES.partition_point(|&n| n < frames).min(SIZES.len() - 1);
        ui.spacing_mut().slider_width = (ui.available_size_before_wrap().x
            - tokens::BUFFER_LABEL_WIDTH)
            .clamp(tokens::METER_LENGTH, tokens::BUFFER_SLIDER_WIDTH);
        let slider = ui.add(Slider::new(&mut step, 0..=SIZES.len() - 1).show_value(false));
        probe::identify(
            &slider.clone().accessible_name("Buffer size"),
            "studio.audio.buffer",
        );
        if slider.changed() {
            settings.frames = Some(SIZES[step]);
        }
        probe::identify(
            &ui.monospace(format!("{frames} frames")),
            "studio.audio.frames",
        );
        if let Some(rate) = settings.sample_rate.or_else(|| rates.map(|r| r.default)) {
            ui.monospace(format!("{:.1} ms", frames as f64 * 1000.0 / rate as f64))
                .on_hover_text("Duration of one callback buffer");
        }
    });
}

fn parallel(ui: &mut Ui, settings: &mut AudioSettings, cores: &[u16], engine: &EngineApi) {
    ui.horizontal_wrapped(|ui| {
        ui.heading("Parallel chains");
        kit::toggle(
            ui,
            "studio.audio.parallel",
            "Parallel chains",
            &mut settings.parallel_chains,
        );
    });
    ui.label("Sample rate and chain assignments take effect at the next start.");
    if let Some(info) = engine.audio.info() {
        if let Some(why) = info.chains.refused {
            ui.colored_label(tokens::METER_HOT, why);
        } else if !info.chains.cores.is_empty() {
            ui.weak(format!("Running on cores {:?}", info.chains.cores));
        }
    }
    ui.add_enabled_ui(settings.parallel_chains, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.label("Cores");
            let selected = &mut settings.chain_cores;
            if kit::pill(ui, "studio.audio.cores.auto", "Auto", selected.is_empty()).clicked() {
                selected.clear();
            }

            let count = cores
                .iter()
                .filter(|c| selected.is_empty() || selected.contains(c))
                .count();
            for &core in cores {
                let on = selected.is_empty() || selected.contains(&core);
                let id = format!("studio.audio.core.{core}");
                if ui
                    .add_enabled_ui(!on || count > 2, |ui| {
                        kit::pill(ui, &id, &core.to_string(), on)
                    })
                    .inner
                    .clicked()
                {
                    if selected.is_empty() {
                        *selected = cores.to_vec();
                    }
                    if on {
                        selected.retain(|c| *c != core);
                    } else {
                        selected.push(core);
                    }
                }
            }
        });
        if cores.len() < 2 {
            ui.weak("Parallel playback needs at least two available cores.");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_for_one_card_does_not_restore_it_after_an_external_switch() {
        let saved = AudioSettings {
            audio_device: Some("A".into()),
            ..Default::default()
        };
        let mut draft = Draft {
            settings: saved.clone(),
            saved,
            revision: None,
        };
        draft.settings.sample_rate = Some(96_000);
        draft.settings.parallel_chains = true;
        draft.settings.chain_cores = vec![2, 4];
        let mut current = AudioSettings {
            audio_device: Some("B".into()),
            frames: Some(192),
            ..Default::default()
        };
        draft.overlay(&mut current);
        assert_eq!(current.audio_device.as_deref(), Some("B"));
        assert_eq!(current.frames, Some(192));
        assert_eq!(current.sample_rate, None);
        assert!(current.parallel_chains);
        assert_eq!(current.chain_cores, [2, 4]);
    }

    #[test]
    fn a_change_to_another_setting_during_a_slow_switch_is_preserved() {
        let dir =
            std::env::temp_dir().join(format!("km-studio-other-setting-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        std::fs::write(&file, b"{}").unwrap();
        let audio = Audio::default();
        let result = audio.switch_with(&dir, |settings| {
            settings.frames = Some(192);
            std::fs::write(&file, br#"{"other_app":42}"#).unwrap();
        });
        assert!(result.is_err());
        assert_eq!(device::load_settings(&dir).other["other_app"], 42);
        assert_eq!(audio.settings_revision(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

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
                    .switch_with(api_dir, |settings| {
                        locked.send(()).unwrap();
                        proceed.recv_timeout(Duration::from_secs(5)).unwrap();
                        settings.audio_device = Some("B".into());
                        settings.frames = Some(512);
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
