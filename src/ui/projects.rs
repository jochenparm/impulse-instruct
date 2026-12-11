//! Shared Project menu, named checkpoints and portable project files.
use std::path::PathBuf;

use crossbeam_channel::{Receiver, TryRecvError, bounded};
use egui::{Context, Key, KeyboardShortcut, Modifiers, Ui};

use super::probe;
use crate::command::Author;
use crate::projects::{CHECKPOINT_NEEDS_GIT, Handle, Listed, file};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Naming {
    Checkpoint,
    Duplicate,
    Rename,
}

impl Naming {
    fn dialog(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Checkpoint => (
                "project.dialog.checkpoint",
                "Checkpoint project",
                "Checkpoint",
            ),
            Self::Duplicate => (
                "project.dialog.duplicate",
                "Duplicate project as",
                "Duplicate",
            ),
            Self::Rename => ("project.dialog.rename", "Rename project", "Rename"),
        }
    }
}

#[derive(Clone)]
pub(super) enum Action {
    New,
    List,
    Open(String),
    Name(Naming),
    Named(Naming, String),
    PickImport,
    Import(PathBuf),
    PickExport,
    Export { path: PathBuf, replace: bool },
}

enum Dialog {
    Open(Vec<Listed>),
    Name {
        operation: Naming,
        name: String,
        focus: bool,
    },
    ReplaceExport(PathBuf),
    Error(String),
}

enum Next {
    Done,
    Show(Dialog),
    Chosen(Action),
}

impl Action {
    /// File dialogs, directory reads and plugin state capture all run off the window thread.
    fn run(self, projects: &Handle) -> Result<Next, String> {
        let picker = |title| {
            rfd::FileDialog::new()
                .set_title(title)
                .add_filter("Kapellmeister project", &[file::EXTENSION])
        };
        match self {
            Self::List => return Ok(Next::Show(Dialog::Open(projects.list()?))),
            Self::Name(operation) => {
                let name = if operation == Naming::Rename {
                    projects.status().name
                } else {
                    String::new()
                };
                return Ok(Next::Show(Dialog::Name {
                    operation,
                    name,
                    focus: true,
                }));
            }
            Self::Named(Naming::Checkpoint, name) => {
                projects.checkpoint(&name, Author::User)?;
            }
            Self::Named(Naming::Duplicate, name) => {
                projects.duplicate(&name, Author::User)?;
            }
            Self::Named(Naming::Rename, name) => {
                projects.rename(&name)?;
            }
            Self::PickImport => {
                return Ok(picker("Import project")
                    .pick_file()
                    .map_or(Next::Done, |path| Next::Chosen(Self::Import(path))));
            }
            Self::PickExport => {
                let name = projects.status().name;
                return Ok(picker("Export project copy")
                    .set_file_name(format!("{name}.{}", file::EXTENSION))
                    .save_file()
                    .map_or(Next::Done, |path| {
                        Next::Chosen(Self::Export {
                            path,
                            replace: false,
                        })
                    }));
            }
            Self::Export { path, replace } => {
                if !replace && path.try_exists().map_err(|why| why.to_string())? {
                    return Ok(Next::Show(Dialog::ReplaceExport(path)));
                }
                projects.export(&path, replace)?;
            }
            Self::New => {
                projects.new_project(Author::User)?;
            }
            Self::Open(name) => {
                projects.open(&name, Author::User)?;
            }
            Self::Import(path) => {
                projects.import(&path)?;
            }
        }
        Ok(Next::Done)
    }
}

#[derive(Default)]
pub(super) struct Projects {
    dialog: Option<Dialog>,
    /// The action running, and whether it puts another project in place.
    worker: Option<(Receiver<Result<Next, String>>, bool)>,
    title: String,
}

pub(super) struct Activity {
    busy: bool,
    history_off: Option<String>,
    error: Option<String>,
    warning: Option<String>,
}

impl Activity {
    pub(super) fn show(self, ui: &mut Ui) {
        if self.busy {
            ui.spinner();
        }
        if let Some(reason) = self.history_off {
            let notice = format!("History off · {reason}");
            let label = ui
                .label("History off")
                .accessible_name(&notice)
                .on_hover_text(&reason);
            probe::identify(&label, "project.history.off");
        }
        if let Some(reason) = self.warning {
            let label = ui
                .label("Project notice")
                .accessible_name(&reason)
                .on_hover_text(&reason);
            probe::identify(&label, "project.status.warning");
        }
        if let Some(reason) = self.error {
            let label = ui
                .label("Project error")
                .accessible_name(&reason)
                .on_hover_text(&reason);
            probe::identify(&label, "project.status.error");
        }
    }
}

impl Projects {
    pub fn reset_project(&mut self) {
        self.dialog = None;
        // A native picker may still return a path for the previous project,
        // but what an open, new, duplicate or import says belongs to the project it made.
        self.worker = self.worker.take().filter(|(_, switches)| *switches);
    }

    pub(super) fn checkpoint(&mut self, ctx: &Context, projects: &Handle) {
        if self.ready(projects) {
            let status = projects.status();
            if status.history_enabled {
                self.run(ctx, projects, Action::Name(Naming::Checkpoint));
            } else {
                self.dialog = Some(Dialog::Error(
                    status
                        .history_off_reason
                        .unwrap_or_else(|| CHECKPOINT_NEEDS_GIT.into()),
                ));
            }
        }
    }

    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    fn run(&mut self, ctx: &Context, projects: &Handle, action: Action) {
        let (tx, rx) = bounded(1);
        let switches = matches!(
            action,
            Action::New | Action::Open(_) | Action::Import(_) | Action::Named(Naming::Duplicate, _)
        );
        self.worker = Some((rx, switches));
        self.dialog = None;
        let projects = projects.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(action.run(&projects));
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
            Ok(Next::Chosen(action)) => self.run(ctx, projects, action),
            Ok(Next::Show(dialog)) => self.dialog = Some(dialog),
            Err(why) => self.dialog = Some(Dialog::Error(why)),
        }
    }

    pub(super) fn ready(&self, projects: &Handle) -> bool {
        !projects.status().busy && self.worker.is_none() && self.dialog.is_none()
    }

    pub(super) fn request(&mut self, ctx: &Context, projects: &Handle, action: Action) {
        if self.ready(projects) {
            self.run(ctx, projects, action);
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
        let title = format!("{} - Kapellmeister", status.name);
        if self.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let history_off = (!status.history_enabled).then(|| {
            status
                .history_off_reason
                .unwrap_or_else(|| CHECKPOINT_NEEDS_GIT.to_owned())
        });
        let shortcut = |key| Some(KeyboardShortcut::new(Modifiers::COMMAND, key));
        let duplicate = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let entries = [
            ("project.new", "New", shortcut(Key::N), Action::New),
            ("project.open", "Open…", shortcut(Key::O), Action::List),
            (
                "project.checkpoint",
                "Checkpoint…",
                shortcut(Key::S),
                Action::Name(Naming::Checkpoint),
            ),
            (
                "project.duplicate",
                "Duplicate as…",
                Some(duplicate),
                Action::Name(Naming::Duplicate),
            ),
            (
                "project.rename",
                "Rename…",
                None,
                Action::Name(Naming::Rename),
            ),
            ("project.export", "Export copy…", None, Action::PickExport),
            ("project.import", "Import…", None, Action::PickImport),
        ];
        let enabled = |action: &Action| {
            status.history_enabled || !matches!(action, Action::Name(Naming::Checkpoint))
        };
        let ready = !status.busy && self.worker.is_none() && self.dialog.is_none();
        let mut selected = None;
        if ready && !ctx.text_edit_focused() {
            // egui accepts additional Shift on a shortcut. Match Duplicate first.
            selected = entries.iter().rev().find_map(|(_, _, key, action)| {
                key.filter(|key| ctx.input_mut(|i| i.consume_shortcut(key)))
                    .and_then(|_| enabled(action).then(|| action.clone()))
            });
        }
        let menu = ui.add_enabled_ui(ready, |ui| {
            let (menu, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
                for reason in status.error.iter().chain(&status.warning) {
                    ui.set_max_width(320.0);
                    ui.add(egui::Label::new(reason).wrap());
                    ui.separator();
                }
                for (id, label, key, action) in entries {
                    let mut button = egui::Button::new(label);
                    if let Some(key) = key {
                        button = button.shortcut_text(ui.ctx().format_shortcut(&key));
                    }
                    let response = ui.add_enabled(enabled(&action), button);
                    probe::identify(&response, id);
                    if response.clicked() {
                        selected = Some(action);
                        ui.close();
                    } else if let Some(reason) =
                        history_off.as_deref().filter(|_| !enabled(&action))
                    {
                        let description = if reason == CHECKPOINT_NEEDS_GIT {
                            reason.to_owned()
                        } else {
                            format!("{reason}\n{CHECKPOINT_NEEDS_GIT}")
                        };
                        ui.ctx().accesskit_node_builder(response.id, |node| {
                            node.set_description(description.as_str())
                        });
                        response.on_disabled_hover_text(&description);
                        ui.label(CHECKPOINT_NEEDS_GIT);
                    }
                }
            });
            probe::identify(&menu, "project.menu");
            menu
        });
        if let Some(action) = selected {
            self.run(ui.ctx(), projects, action);
        }
        let activity = Activity {
            busy: self.worker.is_some() || status.busy,
            warning: status.warning,
            error: status
                .error
                .filter(|error| history_off.as_ref() != Some(error)),
            history_off,
        };
        egui::InnerResponse::new(activity, menu.inner)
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
                            ui.label("No projects.");
                        }
                        egui::ScrollArea::vertical()
                            .max_height(280.0)
                            .show(ui, |ui| {
                                for entry in entries {
                                    let button = ui.add_enabled(
                                        entry.error.is_none(),
                                        egui::Button::new(&entry.name),
                                    );
                                    probe::identify(
                                        &button,
                                        &format!("project.dialog.open.{}", entry.name),
                                    );
                                    if button.clicked() {
                                        selected = Some(Action::Open(entry.name.clone()));
                                    }
                                    if let Some(reason) = &entry.error {
                                        ui.label(reason);
                                    }
                                }
                            });
                    }
                    Dialog::Name {
                        operation,
                        name,
                        focus,
                    } => {
                        let (id, title, verb) = operation.dialog();
                        probe::identify(&ui.heading(title), id);
                        let field = ui.add(egui::TextEdit::singleline(name).hint_text(
                            if *operation == Naming::Checkpoint {
                                "Checkpoint name"
                            } else {
                                "Project name"
                            },
                        ));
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
                        let history_off =
                            *operation == Naming::Checkpoint && !projects.status().history_enabled;
                        if history_off {
                            ui.label(CHECKPOINT_NEEDS_GIT);
                        }
                        let enabled = valid.is_ok() && !history_off;
                        let confirm = ui.add_enabled(enabled, egui::Button::new(verb));
                        probe::identify(&confirm, "project.dialog.confirm");
                        if enabled && (confirm.clicked() || enter) {
                            selected = Some(Action::Named(*operation, name.clone()));
                        }
                    }
                    Dialog::ReplaceExport(path) => {
                        ui.label(format!("Replace the file {}?", path.display()));
                        let confirm = ui.button("Replace");
                        probe::identify(&confirm, "project.dialog.confirm");
                        if confirm.clicked() {
                            selected = Some(Action::Export {
                                path: path.clone(),
                                replace: true,
                            });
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
                let dismiss = ui.button(dismiss);
                probe::identify(&dismiss, "project.dialog.dismiss");
                if dismiss.clicked() {
                    ui.close();
                }
                selected
            });
        if let Some(action) = response.inner {
            self.run(ctx, projects, action);
        } else if response.should_close() {
            self.dialog = None;
        }
    }
}
