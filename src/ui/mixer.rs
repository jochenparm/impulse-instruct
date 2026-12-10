use egui::{RichText, ScrollArea, Slider, Ui};

use crate::command::Command;
use crate::conductor::Handle;
use crate::model::{Project, StripMix, TrackId};
use crate::ui::{theme, widgets};

#[derive(Clone, Copy)]
enum Fader {
    Gain(f32),
    Pan(f32),
}

impl Fader {
    fn command(self, track: TrackId) -> Command {
        let (gain, pan) = match self {
            Self::Gain(v) => (Some(v), None),
            Self::Pan(v) => (None, Some(v)),
        };
        Command::SetMix {
            track,
            gain,
            pan,
            mute: None,
            solo: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Mixer {
    /// Drag values live in the window until the single undoable commit on release.
    pending: Option<(TrackId, Fader)>,
}

impl Mixer {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        selected: Option<TrackId>,
        handle: &Handle,
    ) -> Option<TrackId> {
        widgets::section_header(ui, "MIXER");
        if project.tracks.is_empty() {
            ui.label(RichText::new("No tracks.").color(theme::SMOKE));
            return None;
        }
        let mut select = None;
        ScrollArea::horizontal()
            .id_salt("mixer_strips")
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for track in &project.tracks {
                        ui.push_id(track.id, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(120.0);
                                if ui
                                    .selectable_label(selected == Some(track.id), &track.name)
                                    .clicked()
                                {
                                    select = Some(track.id);
                                }
                                let StripMix {
                                    mut gain,
                                    mut pan,
                                    mute,
                                    solo,
                                } = track.mix;
                                if let Some((id, fader)) = self.pending
                                    && id == track.id
                                {
                                    match fader {
                                        Fader::Gain(v) => gain = v,
                                        Fader::Pan(v) => pan = v,
                                    }
                                }
                                let mut changed = None;
                                let slider = ui
                                    .add(Slider::new(&mut gain, 0.0..=2.0).show_value(false))
                                    .on_hover_text("Volume (1.0 = unity)");
                                if slider.changed() {
                                    changed = Some(Fader::Gain(gain));
                                }
                                ui.label(format!("Gain {:.0}%", gain * 100.0));
                                if widgets::pan_slider(ui, &mut pan, 104.0) {
                                    changed = Some(Fader::Pan(pan));
                                }
                                if let Some(fader) = changed {
                                    self.pending = Some((track.id, fader));
                                }
                                ui.horizontal(|ui| {
                                    if ui.selectable_label(mute, "Mute").clicked() {
                                        handle.user(
                                            "Mute track",
                                            Command::SetMix {
                                                track: track.id,
                                                gain: None,
                                                pan: None,
                                                mute: Some(!mute),
                                                solo: None,
                                            },
                                        );
                                    }
                                    if ui.selectable_label(solo, "Solo").clicked() {
                                        handle.user(
                                            "Solo track",
                                            Command::SetMix {
                                                track: track.id,
                                                gain: None,
                                                pan: None,
                                                mute: None,
                                                solo: Some(!solo),
                                            },
                                        );
                                    }
                                });
                            })
                        });
                        ui.separator();
                    }
                });
            });
        if !ui.input(|i| i.pointer.primary_down())
            && let Some((id, fader)) = self.pending.take()
        {
            handle.user("Mix track", fader.command(id));
        }
        select
    }
}
