//! The project's key belongs to the conductor. Fold and the drawing tool are editor preferences.
use super::{ClipView, control, kit, roll::black, tokens};
use crate::{
    command::{Command, digest::note_name},
    model::Key,
    music::{self, ChordQuality, ROOT_NAMES, Scale},
};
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
}

impl Tools {
    pub fn launcher(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let label = ctx
            .key
            .map_or_else(|| "Pitch tools".into(), |key| key.to_string());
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
                kit::button(ui, &ctx.id("pitch.done"), "Done").clicked()
            });
        if dialog.inner || dialog.should_close() {
            self.open = false;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let mut key = ctx.key;
        let root = key.map(|k| k.root);
        let picker = ComboBox::from_id_salt("scale.root")
            .selected_text(root.map_or("No key", |pc| ROOT_NAMES[usize::from(pc)]))
            .show_ui(ui, |ui| {
                if control(
                    ui.selectable_label(root.is_none(), "No key"),
                    &ctx.id("scale.root.none"),
                    "No key",
                )
                .clicked()
                {
                    key = None;
                }
                for (pc, name) in ROOT_NAMES.into_iter().enumerate() {
                    let pc = pc as u8;
                    if control(
                        ui.selectable_label(root == Some(pc), name),
                        &ctx.id(&format!("scale.root.{pc}")),
                        name,
                    )
                    .clicked()
                    {
                        key = Some(Key {
                            root: pc,
                            scale: key.map_or(Scale::default(), |k| k.scale),
                        });
                    }
                }
            });
        control(picker.response, &ctx.id("scale.root"), "Project key");
        ui.add_enabled_ui(key.is_some(), |ui| {
            let mode = ComboBox::from_id_salt("scale.mode")
                .selected_text(key.map_or("Scale", |k| k.scale.name()))
                .show_ui(ui, |ui| {
                    for &scale in Scale::all() {
                        let name = scale.name();
                        let selected = key.is_some_and(|k| k.scale == scale);
                        let id = ctx.id(&format!("scale.mode.{}", name.replace(' ', "_")));
                        if control(ui.selectable_label(selected, name), &id, name).clicked()
                            && let Some(k) = &mut key
                        {
                            k.scale = scale;
                        }
                    }
                });
            control(mode.response, &ctx.id("scale.mode"), "Project scale");
            if kit::pill(
                ui,
                &ctx.id("scale.fold"),
                "Fold to scale",
                self.folded && key.is_some(),
            )
            .clicked()
            {
                self.folded = !self.folded;
            }
        });
        if key != ctx.key {
            ctx.handle.user("Set project key", Command::SetKey { key });
        }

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
}

pub(super) fn row_color(ctx: &ClipView<'_>, pitch: u8, keyboard: bool) -> Color32 {
    if let Some(key) = ctx.key {
        if pitch % 12 == key.root {
            return if keyboard {
                ctx.color
            } else {
                tokens::GROUND.lerp_to_gamma(ctx.color, 0.3)
            };
        }
        if music::note_in_scale(pitch, key.root, key.scale) {
            return if keyboard {
                tokens::CONTROL
            } else {
                tokens::RAISED
            };
        }
    } else if !black(pitch) {
        return if keyboard {
            tokens::CONTROL
        } else {
            tokens::PANEL
        };
    }
    tokens::GROUND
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
