//! Project menu, named saves and portable project files.
use std::path::PathBuf;

use crossbeam_channel::{Receiver, TryRecvError, bounded};
use egui::{Context, Key, KeyboardShortcut, Modifiers, Ui};

use crate::command::Author;
use crate::projects::{Handle, Listed, UNSAVED, file};

#[derive(Clone)]
enum Action {
    New,
    List,
    Open(String),
    Save,
    Name,
    SaveAs(String),
    PickImport,
    Import(PathBuf),
    PickExport,
    Export(PathBuf),
}

enum Dialog {
    Open(Vec<Listed>),
    Name {
        name: String,
        focus: bool,
    },
    Confirm {
        prompt: String,
        button: &'static str,
        action: Action,
    },
    Error(String),
}

enum Next {
    Done,
    Show(Dialog),
    Chosen(Action),
}

impl Action {
    /// File dialogs, directory reads and plugin state capture all run off the window thread.
    fn run(self, projects: &Handle, confirmed: bool) -> Result<Next, String> {
        let dialog = |title| {
            rfd::FileDialog::new()
                .set_title(title)
                .add_filter("Kapellmeister project", &[file::EXTENSION])
        };
        match &self {
            Self::List => return Ok(Next::Show(Dialog::Open(projects.list()?))),
            Self::Name => {
                let name = projects.status().name.unwrap_or_default();
                return Ok(Next::Show(Dialog::Name { name, focus: true }));
            }
            Self::Save if projects.status().name.is_none() => {
                return Self::Name.run(projects, false);
            }
            Self::Save => {
                projects.save()?;
            }
            Self::SaveAs(name) => {
                if !confirmed
                    && projects.status().name.as_ref() != Some(name)
                    && projects.list()?.iter().any(|entry| &entry.name == name)
                {
                    return Ok(Next::Show(Dialog::Confirm {
                        prompt: format!("Replace the saved project “{name}”?"),
                        button: "Replace",
                        action: self,
                    }));
                }
                projects.save_as(name, confirmed)?;
            }
            Self::PickImport => {
                return Ok(dialog("Import project")
                    .pick_file()
                    .map_or(Next::Done, |path| Next::Chosen(Self::Import(path))));
            }
            Self::PickExport => {
                let name = projects.status().name.unwrap_or_else(|| "Untitled".into());
                return Ok(dialog("Export project copy")
                    .set_file_name(format!("{name}.{}", file::EXTENSION))
                    .save_file()
                    .map_or(Next::Done, |path| Next::Chosen(Self::Export(path))));
            }
            Self::Export(path) => {
                if !confirmed && path.try_exists().map_err(|why| why.to_string())? {
                    return Ok(Next::Show(Dialog::Confirm {
                        prompt: format!("Replace the file {}?", path.display()),
                        button: "Replace",
                        action: self,
                    }));
                }
                projects.export(path, confirmed)?;
            }
            Self::New => {
                return self.after_switch(
                    projects.new_project(confirmed, Author::User),
                    "start a new project",
                );
            }
            Self::Open(name) => {
                return self.after_switch(
                    projects.open(name, confirmed, Author::User),
                    &format!("open “{name}”"),
                );
            }
            Self::Import(path) => {
                return self.after_switch(
                    projects.import(path, confirmed),
                    &format!("import {}", path.display()),
                );
            }
        }
        Ok(Next::Done)
    }

    fn after_switch(&self, result: Result<u64, String>, target: &str) -> Result<Next, String> {
        match result {
            Ok(_) => Ok(Next::Done),
            Err(why) if why == UNSAVED => Ok(Next::Show(Dialog::Confirm {
                prompt: format!("Discard unsaved changes and {target}?"),
                button: "Discard changes",
                action: self.clone(),
            })),
            Err(why) => Err(why),
        }
    }
}

#[derive(Default)]
pub(super) struct Projects {
    dialog: Option<Dialog>,
    worker: Option<Receiver<Result<Next, String>>>,
    title: String,
}

impl Projects {
    pub fn reset_project(&mut self) {
        self.dialog = None;
        // A native picker may still return a path for the previous project.
        self.worker = None;
    }

    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    fn run(&mut self, ctx: &Context, projects: &Handle, action: Action, confirmed: bool) {
        let (tx, rx) = bounded(1);
        self.worker = Some(rx);
        self.dialog = None;
        let projects = projects.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(action.run(&projects, confirmed));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &Context, projects: &Handle) {
        let Some(rx) = &self.worker else { return };
        let next = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("The project worker stopped.".into()),
        };
        self.worker = None;
        match next {
            Ok(Next::Done) => {}
            Ok(Next::Chosen(action)) => self.run(ctx, projects, action, false),
            Ok(Next::Show(dialog)) => self.dialog = Some(dialog),
            Err(why) => self.dialog = Some(Dialog::Error(why)),
        }
    }

    pub fn menu(&mut self, ui: &mut Ui, projects: &Handle) {
        let ctx = ui.ctx();
        self.poll(ctx, projects);
        let status = projects.status();
        let name = status.name.as_deref().unwrap_or("Untitled");
        let mark = if status.dirty { " *" } else { "" };
        let title = format!("{name}{mark} — Kapellmeister");
        if self.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let shortcut = |key| Some(KeyboardShortcut::new(Modifiers::COMMAND, key));
        let save_as = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let entries = [
            ("New", shortcut(Key::N), Action::New),
            ("Open…", shortcut(Key::O), Action::List),
            ("Save", shortcut(Key::S), Action::Save),
            ("Save as…", Some(save_as), Action::Name),
            ("Export copy…", None, Action::PickExport),
            ("Import…", None, Action::PickImport),
        ];
        let ready = !status.busy && self.worker.is_none() && self.dialog.is_none();
        let mut selected = None;
        if ready && !ctx.text_edit_focused() {
            // egui matches shortcuts with extra Shift too: consume Save as before Save.
            selected = entries.iter().rev().find_map(|(_, key, action)| {
                key.filter(|key| ctx.input_mut(|i| i.consume_shortcut(key)))
                    .map(|_| action.clone())
            });
        }
        ui.add_enabled_ui(ready, |ui| {
            ui.menu_button("Project", |ui| {
                for (label, key, action) in entries {
                    let mut button = egui::Button::new(label);
                    if let Some(key) = key {
                        button = button.shortcut_text(ui.ctx().format_shortcut(&key));
                    }
                    if ui.add(button).clicked() {
                        selected = Some(action);
                        ui.close();
                    }
                }
            });
        });
        if let Some(action) = selected {
            self.run(ui.ctx(), projects, action, false);
        }
        if self.worker.is_some() || status.busy {
            ui.spinner();
        }
    }

    pub fn show_dialog(&mut self, ctx: &Context, projects: &Handle, epoch: u64) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let response =
            egui::Modal::new(egui::Id::unique(("project-dialog", epoch))).show(ctx, |ui| {
                ui.set_min_width(260.0);
                let mut selected = None;
                match dialog {
                    Dialog::Open(entries) => {
                        ui.heading("Open project");
                        if entries.is_empty() {
                            ui.label("No saved projects.");
                        }
                        egui::ScrollArea::vertical()
                            .max_height(280.0)
                            .show(ui, |ui| {
                                for entry in entries {
                                    if ui.button(&entry.name).clicked() {
                                        selected = Some((Action::Open(entry.name.clone()), false));
                                    }
                                }
                            });
                    }
                    Dialog::Name { name, focus } => {
                        ui.heading("Save project as");
                        let field =
                            ui.add(egui::TextEdit::singleline(name).hint_text("Project name"));
                        if std::mem::take(focus) {
                            field.request_focus();
                        }
                        let valid = file::valid_name(name);
                        if !name.is_empty()
                            && let Err(why) = &valid
                        {
                            ui.label(why);
                        }
                        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if ui
                            .add_enabled(valid.is_ok(), egui::Button::new("Save"))
                            .clicked()
                            || (enter && valid.is_ok())
                        {
                            selected = Some((Action::SaveAs(name.clone()), false));
                        }
                    }
                    Dialog::Confirm {
                        prompt,
                        button,
                        action,
                    } => {
                        ui.label(prompt.as_str());
                        if ui.button(*button).clicked() {
                            selected = Some((action.clone(), true));
                        }
                    }
                    Dialog::Error(why) => {
                        ui.heading("Project");
                        ui.label(why.as_str());
                    }
                }
                let dismiss = if matches!(dialog, Dialog::Error(_)) {
                    "Close"
                } else {
                    "Cancel"
                };
                if ui.button(dismiss).clicked() {
                    ui.close();
                }
                selected
            });
        if let Some((action, confirmed)) = response.inner {
            self.run(ctx, projects, action, confirmed);
        } else if response.should_close() {
            self.dialog = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unsaved_changes_offer_to_discard_and_retry_the_requested_open() {
        let open = Action::Open("B".into());
        let refusal = |why: &str| open.after_switch(Err(why.into()), "open B");
        assert!(matches!(refusal(UNSAVED), Ok(Next::Show(Dialog::Confirm {
            action: Action::Open(name), ..
        })) if name == "B"));
        for why in [crate::projects::RECORDING, crate::conductor::REPLACED] {
            assert!(matches!(refusal(why), Err(message) if message == why));
        }
    }
}
