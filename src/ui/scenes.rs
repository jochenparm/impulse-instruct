use egui::{ComboBox, Grid, ScrollArea, Ui};

use super::widgets;
use crate::command::Command;
use crate::conductor::Handle;
use crate::model::{Performance, Project, SceneId, SongSlot};

#[derive(Default)]
pub(crate) struct Scenes {
    rename: Option<(SceneId, String)>,
}

impl Scenes {
    pub fn show(&mut self, ui: &mut Ui, project: &Project, perf: &Performance, handle: &Handle) {
        ui.horizontal(|ui| {
            widgets::section_header(ui, "SCENES");
            if ui.button("+ Scene").clicked() {
                handle.user(
                    "Add scene",
                    Command::AddScene {
                        name: format!("Scene {}", project.scenes.len() + 1),
                    },
                );
            }
        });
        ScrollArea::both()
            .id_salt("scene_cells")
            .max_height(ui.available_height() * 0.55)
            .show(ui, |ui| {
                Grid::new("scenes").striped(true).show(ui, |ui| {
                    ui.label("Scene");
                    for t in &project.tracks {
                        ui.label(&t.name);
                    }
                    ui.end_row();
                    for scene in &project.scenes {
                        ui.horizontal(|ui| {
                            if ui.small_button("Launch").clicked() {
                                handle
                                    .user("Launch scene", Command::LaunchScene { scene: scene.id });
                            }
                            if let Some((id, name)) = &mut self.rename
                                && *id == scene.id
                            {
                                let edit =
                                    ui.add(egui::TextEdit::singleline(name).desired_width(95.0));
                                if edit.lost_focus() || ui.button("Save").clicked() {
                                    handle.user(
                                        "Rename scene",
                                        Command::RenameScene {
                                            scene: scene.id,
                                            name: name.clone(),
                                        },
                                    );
                                    self.rename = None;
                                }
                            } else {
                                ui.menu_button(&scene.name, |ui| {
                                    if ui.button("Rename").clicked() {
                                        self.rename = Some((scene.id, scene.name.clone()));
                                        ui.close();
                                    }
                                    if ui.button("Delete scene").clicked() {
                                        handle.user(
                                            "Delete scene",
                                            Command::RemoveScene { scene: scene.id },
                                        );
                                        ui.close();
                                    }
                                });
                            }
                        });
                        for t in &project.tracks {
                            let current = scene.clips.get(&t.id).copied();
                            let name = t
                                .clips
                                .iter()
                                .find(|c| Some(c.id) == current)
                                .map_or("—", |c| c.name.as_str());
                            ComboBox::from_id_salt((scene.id, t.id))
                                .width(95.0)
                                .selected_text(name)
                                .show_ui(ui, |ui| {
                                    let mut selected = current;
                                    ui.selectable_value(&mut selected, None, "Leave playing");
                                    for c in &t.clips {
                                        ui.selectable_value(&mut selected, Some(c.id), &c.name);
                                    }
                                    if selected != current {
                                        handle.user(
                                            "Assign scene clip",
                                            Command::SetSceneClip {
                                                scene: scene.id,
                                                track: t.id,
                                                clip: selected,
                                            },
                                        );
                                    }
                                });
                        }
                        ui.end_row();
                    }
                });
            });
        ui.separator();
        let mut change = None;
        ui.horizontal(|ui| {
            widgets::section_header(ui, "SONG");
            if ui
                .add_enabled(
                    !project.song.slots.is_empty(),
                    egui::Button::new("Play song"),
                )
                .clicked()
            {
                handle.user("Play song", Command::PlaySong);
            }
            let mut looped = project.song.looped;
            if ui.checkbox(&mut looped, "Loop").changed() {
                change = Some(Command::SetSong {
                    slots: project.song.slots.clone(),
                    looped,
                });
            }
            ui.menu_button("+ Scene to chain", |ui| {
                for s in &project.scenes {
                    if ui.button(&s.name).clicked() {
                        let mut slots = project.song.slots.clone();
                        slots.push(SongSlot {
                            scene: s.id,
                            bars: 1,
                        });
                        change = Some(Command::SetSong { slots, looped });
                        ui.close();
                    }
                }
            });
        });
        let (playing, tick) = handle.clock();
        let bar = u64::from(project.tempo.bar_ticks());
        let current = perf
            .song
            .as_ref()
            .filter(|s| playing && tick >= s.start as f64)
            .and_then(|s| project.song.slot_at((tick as u64 - s.start) / bar));
        ScrollArea::vertical().id_salt("song_chain").show(ui, |ui| {
            for (i, s) in project.song.slots.iter().enumerate() {
                ui.horizontal(|ui| {
                    let name = project
                        .scene(s.scene)
                        .map_or("Missing scene", |row| row.name.as_str());
                    ui.label(format!(
                        "{} {}  {name}",
                        if current == Some(i) { "▶" } else { " " },
                        i + 1
                    ));
                    ui.label(format!("{} bars", s.bars));
                    let mut slots = None;
                    if ui.add_enabled(s.bars > 1, egui::Button::new("−")).clicked() {
                        let mut v = project.song.slots.clone();
                        v[i].bars -= 1;
                        slots = Some(v);
                    }
                    if ui
                        .add_enabled(s.bars < u16::MAX, egui::Button::new("+"))
                        .clicked()
                    {
                        let mut v = project.song.slots.clone();
                        v[i].bars += 1;
                        slots = Some(v);
                    }
                    if ui.add_enabled(i > 0, egui::Button::new("↑")).clicked() {
                        let mut v = project.song.slots.clone();
                        v.swap(i, i - 1);
                        slots = Some(v);
                    }
                    if ui
                        .add_enabled(i + 1 < project.song.slots.len(), egui::Button::new("↓"))
                        .clicked()
                    {
                        let mut v = project.song.slots.clone();
                        v.swap(i, i + 1);
                        slots = Some(v);
                    }
                    if ui.small_button("Remove").clicked() {
                        let mut v = project.song.slots.clone();
                        v.remove(i);
                        slots = Some(v);
                    }
                    if let Some(slots) = slots {
                        change = Some(Command::SetSong {
                            slots,
                            looped: project.song.looped,
                        });
                    }
                });
            }
        });
        if let Some(cmd) = change {
            handle.user("Edit song chain", cmd);
        }
    }
}
