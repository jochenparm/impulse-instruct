use std::path::Path;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crossbeam_channel::{Receiver, TryRecvError, bounded};

use super::probe::identify;
use crate::command::{At, Author, Command, Transaction};
use crate::conductor::{Handle, View};

#[derive(Default)]
pub(super) struct Files {
    path: String,
    reveal: bool,
    replace: bool,
    result: Option<Receiver<Result<String, String>>>,
    message: String,
}

impl Files {
    pub fn reveal(&mut self) {
        self.reveal = true;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, handle: &Handle, view: &Arc<View>) {
        if let Some(rx) = &self.result {
            match rx.try_recv() {
                Ok(result) => {
                    self.message = result.unwrap_or_else(|e| e);
                    self.result = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.message = "MIDI file worker closed".into();
                    self.result = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let header = egui::CollapsingHeader::new("MIDI file").open(self.reveal.then_some(true));
        let panel = header.show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let path = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.path).hint_text("Path to a .mid file"),
                    )
                    .accessible_name("Path to a MIDI file");
                identify(&path, "midi-file.path");
                identify(
                    &ui.checkbox(&mut self.replace, "Replace existing file"),
                    "midi-file.replace",
                );
                ui.add_enabled_ui(self.result.is_none() && !self.path.is_empty(), |ui| {
                    for (label, id, import) in [
                        ("Import", "midi-file.import", true),
                        ("Export", "midi-file.export", false),
                    ] {
                        let action = ui.button(label);
                        identify(&action, id);
                        if action.clicked() {
                            self.start(handle.clone(), view.clone(), import);
                        }
                    }
                });
            });
            if !self.message.is_empty() {
                identify(&ui.label(&self.message), "midi-file.status");
            }
        });
        identify(&panel.header_response, "midi-file");
        if self.reveal && panel.fully_open() {
            panel.header_response.scroll_to_me_animation(
                Some(egui::Align::Min),
                egui::style::ScrollAnimation::none(),
            );
            self.reveal = false;
        }
    }

    fn start(&mut self, handle: Handle, view: Arc<View>, import: bool) {
        let path = self.path.clone();
        let replace = self.replace;
        self.message = if import {
            "Importing…"
        } else {
            "Exporting…"
        }
        .into();
        let (tx, rx) = bounded(1);
        self.result = Some(rx);
        std::thread::spawn(move || {
            let result = if import {
                std::fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| {
                        handle
                            .submit_in(
                                view.epoch(),
                                Transaction {
                                    author: Author::User,
                                    label: "Import MIDI".into(),
                                    at: At::Now,
                                    cmds: vec![Command::ImportMidi {
                                        data: STANDARD.encode(bytes),
                                    }],
                                },
                            )
                            .recv()
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())?;
                        Ok(format!("Imported {path}"))
                    })
            } else {
                crate::midi::file::export(&view.session.project).and_then(|bytes| {
                    crate::paths::write_file(Path::new(&path), &bytes, replace)
                        .map_err(|e| e.to_string())?;
                    Ok(format!("Exported {path}"))
                })
            };
            let _ = tx.send(result);
        });
    }
}
