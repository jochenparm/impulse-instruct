//! Transport controls for the new window's top bar.

use egui::{Button, ComboBox, DragValue, Response, Ui};

use crate::command::{Command, digest::position};
use crate::conductor::{ClockSource, Handle, View};
use crate::model::PPQ;
use crate::ui::probe;

/// The conductor receives one edit when the user finishes adjusting a value.
#[derive(Default)]
pub(super) struct Transport {
    bpm: Option<f64>,
    numerator: Option<u8>,
    swing_percent: Option<f64>,
}

fn committed<T: Copy + PartialEq>(
    response: &Response,
    pending: &mut Option<T>,
    edited: T,
    current: T,
) -> Option<T> {
    if response.changed() {
        *pending = Some(edited);
    }
    if response.dragged() {
        return None;
    }
    pending.take().filter(|value| *value != current)
}

impl Transport {
    pub(super) fn show(&mut self, ui: &mut Ui, handle: &Handle, view: &View) {
        let playing = view.session.perf.playing;
        for (label, id, active, command) in [
            ("Play", "transport.play", playing, Command::Play),
            ("Stop", "transport.stop", !playing, Command::Stop),
        ] {
            let mut button = Button::new(label);
            if active {
                button = button.fill(ui.visuals().selection.bg_fill);
            }
            let response = ui.add(button);
            probe::identify(&response, id);
            if response.clicked() {
                handle.user(label, command);
            }
        }

        let tempo = view.session.project.tempo;
        let (_, tick) = handle.clock();
        let at = position(tick.max(0.0) as u64, tempo.bar_ticks());
        probe::identify(&ui.monospace(at), "transport.position");

        let source = match view.tempo_source {
            Some(ClockSource::Midi) => Some(("MIDI", view.effective_bpm)),
            Some(ClockSource::Link) => Some(("Link", view.effective_bpm)),
            None if !view.session.project.tempo_changes.is_empty() => handle
                .shared()
                .clock
                .anchor()
                .filter(|anchor| anchor.rate > 0.0)
                .map(|anchor| ("Song", anchor.rate * 60.0 / f64::from(PPQ))),
            None => None,
        };
        if let Some((source, bpm)) = source {
            let label = ui.label(format!("{source} {bpm:.1} BPM"));
            probe::identify(&label, "transport.tempo.source");
            ui.label("Project");
        }

        let mut bpm = self.bpm.unwrap_or(tempo.bpm);
        let edit = ui.add(
            DragValue::new(&mut bpm)
                .range(20.0..=400.0)
                .speed(0.25)
                .fixed_decimals(1)
                .update_while_editing(false)
                .suffix(" BPM"),
        );
        probe::identify(&edit, "transport.tempo");
        if let Some(bpm) = committed(&edit, &mut self.bpm, bpm, tempo.bpm) {
            handle.user("Set tempo", Command::SetTempo { bpm });
        }

        let mut num = self.numerator.unwrap_or(tempo.num);
        let edit = ui
            .add(
                DragValue::new(&mut num)
                    .range(1..=32)
                    .speed(0.05)
                    .update_while_editing(false),
            )
            .on_hover_text("Beats per bar");
        probe::identify(&edit, "transport.meter.numerator");
        if let Some(num) = committed(&edit, &mut self.numerator, num, tempo.num) {
            handle.user(
                "Set time signature",
                Command::SetMeter {
                    num,
                    den: tempo.den,
                },
            );
        }

        ui.label("/");
        let mut den = tempo.den;
        let picker = ComboBox::from_id_salt("transport.meter.denominator")
            .width(32.0)
            .selected_text(den.to_string())
            .show_ui(ui, |ui| {
                for value in [1, 2, 4, 8, 16] {
                    let entry = ui.selectable_value(&mut den, value, value.to_string());
                    probe::identify(&entry, &format!("transport.meter.denominator.{value}"));
                }
            })
            .response
            .on_hover_text("The note value of one beat");
        probe::identify(&picker, "transport.meter.denominator");
        if den != tempo.den {
            handle.user(
                "Set time signature",
                Command::SetMeter {
                    num: tempo.num,
                    den,
                },
            );
        }

        let current = f64::from(tempo.swing) * 100.0;
        let mut percent = self.swing_percent.unwrap_or(current);
        let edit = ui
            .add(
                DragValue::new(&mut percent)
                    .range(0.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0)
                    .update_while_editing(false)
                    .suffix("% swing"),
            )
            .on_hover_text("At 100 % the off-beat sixteenth sits at 75 % of its pair.");
        probe::identify(&edit, "transport.swing");
        if let Some(percent) = committed(&edit, &mut self.swing_percent, percent, current) {
            let swing = (percent / 100.0) as f32;
            if swing != tempo.swing {
                handle.user("Set swing", Command::SetSwing { swing });
            }
        }
    }
}
