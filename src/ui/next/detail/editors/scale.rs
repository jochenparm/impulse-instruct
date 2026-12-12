//! The project's key belongs to the conductor. Fold and the drawing tool are editor preferences.
use super::{ClipView, control, kit, roll::black, tokens};
use crate::{
    command::{At, Author, Command, Refusal, Transaction, digest::note_name},
    conductor::Done,
    model::Key,
    music::{self, ChordQuality, ROOT_NAMES, Scale},
};
use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Color32, ComboBox, Ui};

const CHORDS: &[(ChordQuality, &str, &str)] = &[
    (ChordQuality::Major, "major", "Major"),
    (ChordQuality::Minor, "minor", "Minor"),
    (ChordQuality::Dim, "dim", "Diminished"),
    (ChordQuality::Aug, "aug", "Augmented"),
    (ChordQuality::Sus2, "sus2", "Sus2"),
    (ChordQuality::Sus4, "sus4", "Sus4"),
    (ChordQuality::Dom7, "dom7", "Dominant 7"),
    (ChordQuality::Maj7, "maj7", "Major 7"),
    (ChordQuality::Min7, "min7", "Minor 7"),
    (ChordQuality::Dim7, "dim7", "Diminished 7"),
];

#[derive(Default)]
pub(super) struct Tools {
    pub folded: bool,
    pub open: bool,
    pub chord: Option<ChordQuality>,
    /// Key displayed when the chooser opened, including an explicit No key.
    picking: Option<Option<Key>>,
    pending: Option<Receiver<Result<Done, Refusal>>>,
    error: Option<String>,
}

impl Tools {
    pub fn launcher(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let label = ctx.key.map_or_else(|| "Pitch tools".into(), key_name);
        if kit::button(ui, &ctx.id("pitch.tools"), &label)
            .accessible_name("Pitch tools")
            .clicked()
        {
            self.open = true;
        }
    }

    pub fn dialog(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        if !self.open {
            return;
        }
        let dialog =
            egui::Modal::new(ui.make_persistent_id("clip.pitch.dialog")).show(ui.ctx(), |ui| {
                ui.heading("Pitch tools");
                self.show(ui, ctx);
                self.feedback(ui, ctx);
                kit::button(ui, &ctx.id("pitch.done"), "Done").clicked()
            });
        if dialog.inner || dialog.should_close() {
            self.open = false;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let name = ctx.key.map_or_else(|| "No key".to_owned(), key_name);
        let picker = ui
            .add_enabled_ui(self.pending.is_none(), |ui| {
                ComboBox::from_id_salt("scale.key")
                    .selected_text(&name)
                    .height(ui.ctx().content_rect().height() / 2.0)
                    .show_ui(ui, |ui| {
                        let displayed = *self.picking.get_or_insert(ctx.key);
                        let selected = choose_key(ui, ctx, displayed);
                        if let Some(key) = selected {
                            ui.close();
                            if key != displayed {
                                self.set_key(ctx, displayed, key);
                            }
                        }
                    })
            })
            .inner;
        if picker.inner.is_none() {
            self.picking = None;
        }
        control(picker.response, &ctx.id("scale.key"), &name)
            .on_hover_text("Project key and scale");
        let mut folded = self.folded && ctx.key.is_some();
        ui.add_enabled_ui(ctx.key.is_some(), |ui| {
            ui.horizontal(|ui| {
                ui.label("Fold to scale");
                if kit::toggle(ui, &ctx.id("scale.fold"), "Fold to scale", &mut folded).changed() {
                    self.folded = folded;
                }
            });
        });

        let name = CHORDS
            .iter()
            .find(|(quality, _, _)| Some(*quality) == self.chord)
            .map_or_else(
                || "Single note".to_owned(),
                |(_, _, name)| format!("Chord · {name}"),
            );
        let picker = ComboBox::from_id_salt("chord")
            .selected_text(name)
            .show_ui(ui, |ui| {
                control(
                    ui.selectable_value(&mut self.chord, None, "Single note"),
                    &ctx.id("chord.single"),
                    "Single note",
                );
                for &(quality, suffix, name) in CHORDS {
                    control(
                        ui.selectable_value(&mut self.chord, Some(quality), name),
                        &ctx.id(&format!("chord.{suffix}")),
                        name,
                    );
                }
            });
        control(picker.response, &ctx.id("chord"), "Note or chord stamp");
    }
    fn set_key(&mut self, ctx: &ClipView<'_>, displayed: Option<Key>, key: Option<Key>) {
        self.error = None;
        self.pending = Some(ctx.handle.submit_checked(
            ctx.epoch,
            Transaction {
                at: At::Now,
                author: Author::User,
                label: "Set project key".into(),
                cmds: vec![Command::SetKey { key }],
            },
            "The project key changed. Choose the root or scale again.",
            move |project| project.key == displayed,
        ));
    }

    pub fn poll(&mut self) {
        if let Some(reply) = &self.pending {
            match reply.try_recv() {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => self.error = Some(err.to_string()),
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("The conductor closed before confirming the key.".into())
                }
                Err(TryRecvError::Empty) => return,
            }
            self.pending = None;
        }
    }

    pub fn feedback(&self, ui: &mut Ui, ctx: &ClipView<'_>) {
        if let Some(error) = &self.error {
            crate::ui::probe::identify(
                &ui.colored_label(tokens::METER_CLIP, error),
                &ctx.id("scale.error"),
            );
        }
    }
}

fn mode_name(scale: Scale) -> String {
    let mut name = scale.name().to_owned();
    name[..1].make_ascii_uppercase();
    name
}

fn key_name(key: Key) -> String {
    format!(
        "{} {}",
        ROOT_NAMES[usize::from(key.root)],
        mode_name(key.scale)
    )
}

fn choose_key(ui: &mut Ui, ctx: &ClipView<'_>, displayed: Option<Key>) -> Option<Option<Key>> {
    let mut chosen = None;
    egui::Grid::new("scale.choices").show(ui, |ui| {
        ui.strong("Root");
        ui.strong("Scale");
        ui.end_row();
        for row in 0..(ROOT_NAMES.len() + 1).max(Scale::all().len()) {
            if row == 0 {
                if control(
                    ui.selectable_label(displayed.is_none(), "No key"),
                    &ctx.id("scale.root.none"),
                    "No key",
                )
                .clicked()
                {
                    chosen = Some(None);
                }
            } else if let Some(&name) = ROOT_NAMES.get(row - 1) {
                let root = (row - 1) as u8;
                if control(
                    ui.selectable_label(displayed.is_some_and(|k| k.root == root), name),
                    &ctx.id(&format!("scale.root.{root}")),
                    name,
                )
                .clicked()
                {
                    chosen = Some(Some(Key {
                        root,
                        scale: displayed.map_or(Scale::default(), |k| k.scale),
                    }));
                }
            } else {
                ui.label("");
            }
            if let Some(&scale) = Scale::all().get(row) {
                let name = mode_name(scale);
                ui.add_enabled_ui(displayed.is_some(), |ui| {
                    let id = ctx.id(&format!("scale.mode.{}", scale.name().replace(' ', "_")));
                    if control(
                        ui.selectable_label(displayed.is_some_and(|k| k.scale == scale), &name),
                        &id,
                        &name,
                    )
                    .clicked()
                    {
                        chosen = Some(displayed.map(|key| Key { scale, ..key }));
                    }
                });
            }
            ui.end_row();
        }
    });
    chosen
}

pub(super) fn row_color(ctx: &ClipView<'_>, pitch: u8) -> Color32 {
    if let Some(key) = ctx.key {
        if pitch % 12 == key.root {
            return tokens::GROUND.lerp_to_gamma(ctx.color, 0.3);
        }
        if music::note_in_scale(pitch, key.root, key.scale) {
            return tokens::RAISED;
        }
    } else if !black(pitch) {
        return tokens::PANEL;
    }
    tokens::GROUND
}

/// A piano key: the root in the track colour, keys of the scale lighter than the others.
pub(super) fn key_color(key: Option<Key>, track: Color32, pitch: u8) -> Color32 {
    let in_scale = match key {
        Some(key) if pitch % 12 == key.root => return track,
        Some(key) => music::note_in_scale(pitch, key.root, key.scale),
        None => false,
    };
    match (black(pitch), in_scale) {
        (true, false) => tokens::GROUND,
        (true, true) => tokens::LINE_STRONG,
        (false, false) => tokens::TEXT_MUTED,
        (false, true) => tokens::TEXT,
    }
}

pub(super) fn row_name(key: Option<Key>, pitch: u8) -> String {
    let name = note_name(pitch);
    let Some(key) = key else { return name };
    let degree = if pitch % 12 == key.root {
        "root"
    } else if music::note_in_scale(pitch, key.root, key.scale) {
        "in scale"
    } else {
        "outside scale"
    };
    format!("{name} · {degree}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_mark_the_root_and_light_the_scale_across_midi() {
        let track = tokens::TRACKS[7].1;
        for key in [
            Key {
                root: 2,
                scale: Scale::Dorian,
            },
            Key {
                root: 4,
                scale: Scale::Major,
            },
        ] {
            for pitch in 0..=127 {
                let plain = key_color(None, track, pitch);
                let white = !black(pitch);
                assert_eq!(white, plain == tokens::TEXT_MUTED, "{pitch}");
                assert_eq!(!white, plain == tokens::GROUND, "{pitch}");
                let keyed = key_color(Some(key), track, pitch);
                if pitch % 12 == key.root {
                    assert_eq!(keyed, track);
                } else if music::note_in_scale(pitch, key.root, key.scale) {
                    assert!(keyed.r() > plain.r(), "{pitch} is in the scale");
                } else {
                    assert_eq!(keyed, plain, "{pitch} is outside the scale");
                }
            }
        }
    }
}
