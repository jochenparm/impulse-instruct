use std::path::Path;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crossbeam_channel::{Receiver, TryRecvError, bounded};

use crate::command::{At, Author, Command, Transaction};
use crate::conductor::{Handle, View};

#[derive(Default)]
pub(super) struct Files {
    path: String,
    replace: bool,
    result: Option<Receiver<Result<String, String>>>,
    message: String,
}

impl Files {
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
        ui.collapsing("MIDI file", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.path).hint_text("Path to a .mid file"));
                ui.checkbox(&mut self.replace, "Replace existing file");
                ui.add_enabled_ui(self.result.is_none() && !self.path.is_empty(), |ui| {
                    if ui.button("Import").clicked() {
                        self.start(handle.clone(), view.clone(), true);
                    }
                    if ui.button("Export").clicked() {
                        self.start(handle.clone(), view.clone(), false);
                    }
                });
            });
            if !self.message.is_empty() {
                ui.label(&self.message);
            }
        });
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
