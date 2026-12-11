//! Project menu, named saves and portable project files.
use std::path::PathBuf;

use crossbeam_channel::{Receiver, TryRecvError, bounded};
use egui::{Context, Key, KeyboardShortcut, Modifiers, Ui};

use super::probe;
use crate::command::Author;
use crate::projects::{Handle, Listed, SAVED_ELSEWHERE, UNSAVED, file};

#[derive(Clone)]
pub(super) enum Action {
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
    /// Closing would lose unsaved work that no autosave keeps.
    Quit,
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
                let name = projects.status().name.unwrap_or_default();
                return Self::SaveAs(name).replacing(projects.save(), confirmed);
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
                let saved = projects.save_as(name, confirmed);
                return self.replacing(saved, confirmed);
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

    /// A save another instance's save of the same name stopped: offer to
    /// replace that file, which the refusal said can be done.
    fn replacing(self, result: Result<String, String>, confirmed: bool) -> Result<Next, String> {
        match (result, &self) {
            (Err(why), Self::SaveAs(name)) if !confirmed && why.contains(SAVED_ELSEWHERE) => {
                Ok(Next::Show(Dialog::Confirm {
                    prompt: format!(
                        "“{name}” was saved by another Kapellmeister since it was opened here. \
                         Replace that file with this project?"
                    ),
                    button: "Replace",
                    action: self,
                }))
            }
            (result, _) => result.map(|_| Next::Done),
        }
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
    /// The action running, and whether it puts another project in place.
    worker: Option<(Receiver<Result<Next, String>>, bool)>,
    title: String,
    /// A save asked for while the autosave was writing: it runs next.
    queued: bool,
    /// The user chose to close without saving.
    leaving: bool,
}

/// The new frame shows project activity after its controls so they stay in place.
pub(super) struct Activity {
    busy: bool,
    queued: bool,
}

impl Activity {
    pub(super) fn show(self, ui: &mut Ui) {
        if self.busy {
            ui.spinner();
        }
        if self.queued {
            ui.label("Saving after the autosave");
        }
    }
}

impl Projects {
    pub fn reset_project(&mut self) {
        self.dialog = None;
        // A native picker may still return a path for the previous project,
        // but what an open, new or import says belongs to the project it made.
        self.worker = self.worker.take().filter(|(_, switches)| *switches);
        self.queued = false;
    }

    /// Save at the next chance, as Ctrl+S does.
    pub fn save(&mut self) {
        self.queued = true;
    }

    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    fn run(&mut self, ctx: &Context, projects: &Handle, action: Action, confirmed: bool) {
        let (tx, rx) = bounded(1);
        let switches = matches!(action, Action::New | Action::Open(_) | Action::Import(_));
        self.worker = Some((rx, switches));
        self.dialog = None;
        let projects = projects.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(action.run(&projects, confirmed));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &Context, projects: &Handle) {
        let Some((rx, _)) = &self.worker else { return };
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

    pub(super) fn ready(&self, projects: &Handle) -> bool {
        !projects.status().busy && self.worker.is_none() && self.dialog.is_none()
    }

    pub(super) fn request(&mut self, ctx: &Context, projects: &Handle, action: Action) {
        if self.ready(projects) {
            self.run(ctx, projects, action, false);
        }
    }

    /// The Project menu behind `button`; its entries and shortcuts are the same in both windows.
    pub(super) fn menu(
        &mut self,
        ui: &mut Ui,
        projects: &Handle,
        button: egui::Button<'_>,
    ) -> egui::InnerResponse<Activity> {
        let ctx = ui.ctx();
        self.poll(ctx, projects);
        let status = projects.status();
        let name = status.name.as_deref().unwrap_or("Untitled");
        let mark = if status.dirty { " *" } else { "" };
        let title = format!("{name}{mark} - Kapellmeister");
        if self.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let shortcut = |key| Some(KeyboardShortcut::new(Modifiers::COMMAND, key));
        let save_as = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let entries = [
            ("project.new", "New", shortcut(Key::N), Action::New),
            ("project.open", "Open…", shortcut(Key::O), Action::List),
            ("project.save", "Save", shortcut(Key::S), Action::Save),
            ("project.save_as", "Save as…", Some(save_as), Action::Name),
            ("project.export", "Export copy…", None, Action::PickExport),
            ("project.import", "Import…", None, Action::PickImport),
        ];
        let ready = self.ready(projects);
        let mut selected = None;
        // Ctrl+S while the autosave writes: save as soon as it is done.
        let save = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
        if status.busy
            && self.worker.is_none()
            && self.dialog.is_none()
            && !ctx.text_edit_focused()
            && !ctx.input(|i| i.modifiers.shift)
            && ctx.input_mut(|i| i.consume_shortcut(&save))
        {
            self.queued = true;
        }
        if ready && std::mem::take(&mut self.queued) {
            selected = Some(Action::Save);
        }
        if ready && selected.is_none() && !ctx.text_edit_focused() {
            // egui matches shortcuts with extra Shift too: consume Save as before Save.
            selected = entries.iter().rev().find_map(|(_, _, key, action)| {
                key.filter(|key| ctx.input_mut(|i| i.consume_shortcut(key)))
                    .map(|_| action.clone())
            });
        }
        let menu = ui.add_enabled_ui(ready, |ui| {
            let (menu, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
                for (id, label, key, action) in entries {
                    let mut button = egui::Button::new(label);
                    if let Some(key) = key {
                        button = button.shortcut_text(ui.ctx().format_shortcut(&key));
                    }
                    let response = ui.add(button);
                    probe::identify(&response, id);
                    if response.clicked() {
                        selected = Some(action);
                        ui.close();
                    }
                }
            });
            probe::identify(&menu, "project.menu");
            menu
        });
        if let Some(action) = selected {
            self.run(ui.ctx(), projects, action, false);
        }
        let activity = Activity {
            busy: self.worker.is_some() || status.busy,
            queued: self.queued,
        };
        egui::InnerResponse::new(activity, menu.inner)
    }

    /// Without the autosave of this instance, unsaved work would go with the
    /// window: ask first.
    pub fn guard_close(&mut self, ctx: &Context, projects: &Handle) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        if asked && !self.leaving && !projects.autosaves() && projects.status().dirty {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::Quit);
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
                                    let button = ui.button(&entry.name);
                                    probe::identify(
                                        &button,
                                        &format!("project.dialog.open.{}", entry.name),
                                    );
                                    if button.clicked() {
                                        selected = Some((Action::Open(entry.name.clone()), false));
                                    }
                                }
                            });
                    }
                    Dialog::Name { name, focus } => {
                        ui.heading("Save project as");
                        let field =
                            ui.add(egui::TextEdit::singleline(name).hint_text("Project name"));
                        probe::identify(&field, "project.dialog.name");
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
                        let save = ui.add_enabled(valid.is_ok(), egui::Button::new("Save"));
                        probe::identify(&save, "project.dialog.save");
                        if save.clicked() || (enter && valid.is_ok()) {
                            selected = Some((Action::SaveAs(name.clone()), false));
                        }
                    }
                    Dialog::Confirm {
                        prompt,
                        button,
                        action,
                    } => {
                        ui.label(prompt.as_str());
                        let confirm = ui.button(*button);
                        probe::identify(&confirm, "project.dialog.confirm");
                        if confirm.clicked() {
                            selected = Some((action.clone(), true));
                        }
                    }
                    Dialog::Error(why) => {
                        ui.heading("Project");
                        ui.label(why.as_str());
                    }
                    Dialog::Quit => {
                        ui.label(
                            "Another Kapellmeister keeps the autosave, so this one does not. \
                             Close without saving the changes?",
                        );
                        let close = ui.button("Close without saving");
                        probe::identify(&close, "project.dialog.close_without_saving");
                        if close.clicked() {
                            self.leaving = true;
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            ui.close();
                        }
                    }
                }
                let dismiss = if matches!(dialog, Dialog::Error(_)) {
                    "Close"
                } else {
                    "Cancel"
                };
                let dismiss = ui.button(dismiss);
                probe::identify(&dismiss, "project.dialog.dismiss");
                if dismiss.clicked() {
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
