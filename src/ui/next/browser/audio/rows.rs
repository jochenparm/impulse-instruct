use super::super::Render;
use super::directory::Entry;
use super::{Browser, Drag, EngineApi, Group, Icon, Job, View, kit, probe, t};
use crate::{
    library::{self, Preview},
    projects::media::Destination,
};
use egui::{ScrollArea, Ui, vec2};
use std::sync::Arc;

impl Browser {
    pub(in crate::ui::next::browser) fn audio_files(
        &mut self,
        ui: &mut Ui,
        engine: &EngineApi,
        view: &Arc<View>,
    ) -> bool {
        if self.group != Group::Files {
            if self.audio.open {
                self.stop(engine);
            }
            self.audio.open = false;
            self.audio.locate = None;
            return false;
        }
        if self.audio.requested {
            self.audio.requested = false;
            self.open_audio(engine, None);
        }
        if !self.audio.open {
            if self.query.is_empty()
                && kit::button(ui, "browser.files.browse", "Browse audio files").clicked()
            {
                self.open_audio(engine, None);
            }
            return false;
        }
        let folder = self.audio.folder.clone();
        ui.horizontal(|ui| {
            let head = ui.strong("Files");
            probe::identify(&head, "browser.heading");
            if kit::button(ui, "audio.back", "Project & MIDI").clicked() {
                self.stop(engine);
                self.audio.open = false;
                self.audio.locate = None;
                self.query.clear();
            }
            if let Some(parent) = folder.as_ref().and_then(|f| f.path.parent())
                && kit::clicked_on(&kit::button(ui, "audio.up", "Up"), parent.to_owned())
            {
                self.browse(engine, parent.to_owned());
            }
        });
        ui.horizontal(|ui| {
            let width = (ui.available_width() - t::BUTTON_HEIGHT - ui.spacing().item_spacing.x)
                .max(t::BUTTON_HEIGHT);
            let path = ui.add(
                egui::TextEdit::singleline(&mut self.audio.path)
                    .desired_width(width)
                    .hint_text("Folder"),
            );
            probe::identify(&path, "audio.path");
            let go = kit::icon_action(ui, "audio.go", "Open folder", Icon::Refresh);
            if go.clicked() || path.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.browse(engine, self.audio.path.clone().into());
            }
        });
        if let Some(clip) = &self.audio.locate {
            ui.label(format!("Choose a recording for “{}”", clip.name));
        } else {
            ui.weak("Drag onto the Timeline or an empty audio slot");
        }
        if self.audio.job.is_some() {
            ui.label("Preparing audio…");
        }
        if !self.message.is_empty() {
            probe::identify(&ui.label(&self.message), "audio.message");
        }
        if self.audio.listing.is_some() {
            ui.spinner();
            return true;
        }
        let Some(folder) = folder else { return true };
        let lower = self.query.to_lowercase();
        let rows: Vec<_> = folder
            .entries
            .iter()
            .filter(|e| lower.is_empty() || e.name.to_lowercase().contains(&lower))
            .collect();
        if rows.is_empty() {
            ui.weak("No folders or WAV, AIFF or FLAC files");
        }
        ScrollArea::vertical()
            .id_salt(("audio.files", &folder.path, &lower))
            .auto_shrink([false, false])
            .show_rows(ui, t::LIBRARY_ROW_HEIGHT, rows.len(), |ui, range| {
                for entry in &rows[range] {
                    let size = vec2(ui.available_width(), t::LIBRARY_ROW_HEIGHT);
                    ui.push_id(&entry.source, |ui| {
                        ui.allocate_ui_with_layout(
                            size,
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                self.audio_row(ui, engine, view, entry);
                            },
                        );
                    });
                }
            });
        true
    }

    fn audio_row(&mut self, ui: &mut Ui, engine: &EngineApi, view: &Arc<View>, entry: &Entry) {
        let Some(detail) = &entry.detail else {
            ui.label(Icon::Folder.text().color(t::TEXT_MUTED));
            let folder = ui.add(egui::Button::new(&entry.name).truncate().frame(false));
            probe::identify(&folder, &format!("audio.folder.{}", entry.name));
            if kit::clicked_on(&folder, entry.source.clone()) {
                self.browse(engine, entry.source.path.clone());
            }
            return;
        };
        let playing = self.preview_key.as_ref().is_some_and(|(group, name)| {
            *group == Group::Files && name == &entry.source.path.to_string_lossy()
        }) && (matches!(self.rendering, Render::Preparing(_))
            || self.preview_playing());
        let rate = engine
            .audio
            .info()
            .filter(|_| engine.previews.is_some())
            .map(|i| i.sample_rate);
        let (title, icon) = if playing {
            ("Stop", Icon::Stop)
        } else {
            ("Preview", Icon::Play)
        };
        let button = ui
            .add_enabled_ui(
                playing || rate.is_some() && matches!(self.rendering, Render::Idle),
                |ui| {
                    kit::icon_button(
                        ui,
                        &format!("audio.preview.{}", entry.name),
                        &format!("{title} {}", entry.name),
                        icon,
                        playing,
                    )
                },
            )
            .inner;
        if kit::clicked_on(&button, (view.epoch(), entry.source.clone(), playing)) {
            self.stop(engine);
            if !playing && let Some(rate) = rate {
                self.message.clear();
                let file = entry.source.clone();
                self.preview_key = Some((Group::Files, file.path.to_string_lossy().into_owned()));
                self.rendering.start(|| {
                    Job::spawn("Preview audio", move || {
                        let prepared = file.read(rate)?;
                        let pcm = prepared.source.pcm().ok_or("Missing audio")?;
                        Ok(Preview {
                            frames: Arc::from(pcm.samples.as_slice()),
                            sample_rate: rate,
                            waveform: library::waveform(&pcm.samples, library::WAVEFORM),
                        })
                    })
                });
            }
        }
        let locate = self.audio.locate.clone();
        let badge = entry
            .source
            .path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_uppercase();
        let badge_width = if ui.available_width() > t::CLIP_WIDTH {
            t::LIBRARY_ROW_HEIGHT
        } else {
            0.0
        };
        let row = ui
            .vertical(|ui| {
                ui.spacing_mut().item_spacing.y = t::SPACE_XS;
                ui.set_width(ui.available_width() - badge_width);
                ui.add(
                    egui::Label::new(egui::RichText::new(&entry.name).strong())
                        .truncate()
                        .selectable(false),
                );
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(detail)
                            .size(t::CAPTION)
                            .color(t::TEXT_MUTED),
                    )
                    .truncate()
                    .selectable(false),
                );
            })
            .response;
        if badge_width > 0.0 {
            egui::Frame::new()
                .stroke(egui::Stroke::new(t::HAIRLINE, t::LINE_STRONG))
                .corner_radius(t::RADIUS_MARKER)
                .inner_margin(t::SPACE_XS as i8)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(badge)
                            .monospace()
                            .size(t::CAPTION)
                            .color(t::TEXT_MUTED),
                    );
                });
        }
        let sense = if locate.is_some() {
            egui::Sense::click()
        } else {
            egui::Sense::drag()
        };
        let r = ui
            .interact(row.rect, row.id.with("audio"), sense)
            .on_hover_text(&entry.name);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &entry.name));
        probe::identify(&r, &format!("audio.file.{}", entry.name));
        if playing {
            self.progress(ui, &r);
        }
        if let Some(clip) = locate {
            if kit::clicked_on(
                &r,
                (
                    view.epoch(),
                    entry.source.clone(),
                    super::Owner(clip.clone()),
                ),
            ) {
                self.import(
                    engine,
                    view.epoch(),
                    Destination::Locate(clip),
                    entry.source.clone(),
                );
            }
        } else if r.drag_started_by(egui::PointerButton::Primary) {
            r.dnd_set_drag_payload(Drag {
                file: entry.source.clone(),
                view: view.clone(),
            });
        }
    }
}
