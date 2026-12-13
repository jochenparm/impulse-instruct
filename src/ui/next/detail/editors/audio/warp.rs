//! Source tempo, tuning and anchors are one edit per gesture.
use super::*;
use crate::model::audio::{Warp, WarpMode};

fn label(mode: WarpMode) -> &'static str {
    match mode {
        WarpMode::Beats => "Beats",
        WarpMode::Tones => "Tones",
        WarpMode::Texture => "Texture",
        WarpMode::Repitch => "Re-pitch",
    }
}

impl Panel<'_> {
    pub(super) fn warp_controls(&mut self, ui: &mut Ui) {
        let detected = self.next.detect_tempo();
        let fallback = self.ctx.project.tempo.bpm;
        let mut warp = self.next.warp.clone().unwrap_or_else(|| {
            let mut warp = Warp::new(detected.unwrap_or(fallback));
            warp.enabled = false;
            warp
        });
        let previous = warp.clone();
        ui.horizontal(|ui| {
            ui.label("Warp");
            let mut enabled = warp.enabled;
            let response = kit::toggle(ui, &self.ctx.id("audio.warp"), "Warp", &mut enabled);
            if kit::clicked_on(&response, self.target.clone()) {
                warp.enabled = enabled;
                self.changed = true;
            }
            if warp.enabled {
                let menu = egui::ComboBox::from_id_salt("warp-mode")
                    .selected_text(label(warp.mode))
                    .show_ui(ui, |ui| {
                        for mode in [
                            WarpMode::Beats,
                            WarpMode::Tones,
                            WarpMode::Texture,
                            WarpMode::Repitch,
                        ] {
                            let text = label(mode);
                            let option = ui.selectable_label(warp.mode == mode, text);
                            let option = control(
                                option,
                                &self.ctx.id(&format!("audio.mode.{}", text.to_lowercase())),
                                text,
                            );
                            if kit::clicked_on(&option, self.target.clone()) {
                                warp.mode = mode;
                                self.changed = true;
                                ui.close();
                            }
                        }
                    });
                control(menu.response, &self.ctx.id("audio.mode"), "Warp mode");
            } else if let Some(bpm) = detected {
                ui.label(format!("{bpm} BPM detected"));
            }
        });
        if warp.enabled {
            self.original_tempo(ui, &mut warp);
            ui.horizontal(|ui| {
                if warp.mode == WarpMode::Repitch {
                    ui.label("Pitch follows playback speed");
                } else {
                    warp.transpose = self.knob(
                        ui,
                        "transpose",
                        "Transpose",
                        i16::from(warp.transpose),
                        48,
                        "st",
                    ) as i8;
                    warp.detune = self.knob(ui, "detune", "Detune", warp.detune, 100, "ct");
                    ui.label(format!("{:.2}×", fallback / warp.bpm))
                        .on_hover_text("Speed at the song's base tempo");
                }
            });
        }
        if warp != previous {
            self.next.warp = Some(warp);
        }
    }

    fn original_tempo(&mut self, ui: &mut Ui, warp: &mut Warp) {
        ui.horizontal(|ui| {
            ui.label("BPM");
            let mut bpm = warp.bpm;
            let response = ui.add(
                DragValue::new(&mut bpm)
                    .speed(0.1)
                    .range(20.0..=400.0)
                    .max_decimals(2)
                    .update_while_editing(false),
            );
            self.field(response, "bpm", "Original BPM");
            for (id, name, ratio) in [("half", "½", 0.5), ("double", "×2", 2.)] {
                let changed = warp.bpm * ratio;
                let response =
                    ui.add_enabled((20.0..=400.0).contains(&changed), egui::Button::new(name));
                let response = control(response, &self.ctx.id(&format!("audio.{id}")), name);
                if kit::clicked_on(&response, self.target.clone()) {
                    bpm = changed;
                    self.changed = true;
                }
            }
            if bpm != warp.bpm {
                // Always scale from the committed pins, not the rounded positions
                // from the previous frame of a tempo drag.
                let source = self
                    .ctx
                    .clip
                    .audio
                    .as_ref()
                    .and_then(|a| a.warp.as_ref())
                    .unwrap_or(warp);
                let mut next = source.clone();
                next.bpm = bpm;
                for mark in &mut next.markers {
                    mark.tick = (f64::from(mark.tick) * bpm / source.bpm).round() as u32;
                }
                if next.check(&self.next.media).is_ok() {
                    *warp = next;
                } else {
                    ui.label("Pins would overlap");
                }
            }
        });
    }

    fn knob(
        &mut self,
        ui: &mut Ui,
        id: &str,
        name: &str,
        current: i16,
        limit: i16,
        unit: &str,
    ) -> i16 {
        let full = f32::from(limit) * 2.;
        let mut pos = 0.5 + f32::from(current) / full;
        let value = format!("{current:+} {unit}");
        let face = kit::KnobFace {
            readout: Some(&value),
            step: Some(1. / full),
            ..Default::default()
        };
        let r = kit::parameter_knob(
            ui,
            &self.ctx.id(&format!("audio.{id}")),
            name,
            &mut pos,
            self.ctx.color,
            face,
        );
        self.field(r, id, name);
        ((pos - 0.5) * full).round() as i16
    }
}
