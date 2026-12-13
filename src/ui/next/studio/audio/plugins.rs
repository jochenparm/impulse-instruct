//! Scan results come from the same registry and block list as the Browser.
use std::{
    path::PathBuf,
    sync::Arc,
    thread::{self, JoinHandle},
    time::SystemTime,
};

use egui::{ScrollArea, Ui};

use crate::{
    api::EngineApi,
    engine::registry::{self, Blocked, Entry},
    ui::{
        next::{
            kit::{self, icon::Icon},
            tokens,
        },
        probe,
    },
};

struct Folders {
    entries: Arc<Vec<Entry>>,
    paths: Vec<PathBuf>,
    extra: Vec<PathBuf>,
    blocked: Vec<Blocked>,
    scanned: Option<SystemTime>,
    edited: bool,
}

impl Folders {
    fn read(
        data_dir: PathBuf,
        entries: Arc<Vec<Entry>>,
        edit: Option<(PathBuf, bool)>,
    ) -> Result<Self, String> {
        let edited = edit.is_some();
        if let Some((path, add)) = edit {
            registry::edit_folder(&data_dir, &path, add)?;
        }
        let extra = registry::extra_folders(&data_dir)?;
        let (blocked, scanned) = registry::last_scan(&data_dir);
        let mut paths: Vec<_> = registry::folders(&extra)
            .into_iter()
            .map(|(_, path)| path)
            .filter(|path| path.is_dir() || extra.contains(path))
            .collect();
        paths.sort();
        paths.dedup();
        Ok(Self {
            entries,
            paths,
            extra,
            blocked,
            scanned,
            edited,
        })
    }
}

#[derive(Default)]
pub(super) struct Plugins {
    folders: Option<Folders>,
    read: Option<JoinHandle<Result<Folders, String>>>,
    new: Option<String>,
    error: Option<String>,
}

impl Plugins {
    fn load(&mut self, engine: &EngineApi, edit: Option<(PathBuf, bool)>) {
        let dir = engine.data_dir.clone();
        let entries = engine.registry.list();
        self.error = None;
        self.read = Some(thread::spawn(move || Folders::read(dir, entries, edit)));
    }

    pub(super) fn show(&mut self, ui: &mut Ui, engine: &EngineApi) {
        let scan = engine.rescan.status();
        if self.read.as_ref().is_some_and(|job| job.is_finished()) {
            match self
                .read
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err("Could not read plugin folders".into()))
            {
                Ok(folders) => {
                    if folders.edited {
                        self.new = None;
                    }
                    self.folders = Some(folders);
                }
                Err(why) => self.error = Some(why),
            }
        }
        if self.read.is_none()
            && self.error.is_none()
            && !scan.running
            && self
                .folders
                .as_ref()
                .is_none_or(|f| !Arc::ptr_eq(&f.entries, &engine.registry.list()))
        {
            self.load(engine, None);
        }
        let idle = !scan.running && self.read.is_none();
        ui.horizontal_wrapped(|ui| {
            ui.heading("Plugins");
            let found = engine.registry.list().len();
            let age = self
                .folders
                .as_ref()
                .and_then(|f| f.scanned)
                .and_then(|t| t.elapsed().ok())
                .map(|d| match d.as_secs() {
                    0..60 => " · scanned just now".to_owned(),
                    s @ 60..3600 => format!(" · scanned {} min ago", s / 60),
                    s @ 3600..86400 => format!(" · scanned {} h ago", s / 3600),
                    s => format!(" · scanned {} d ago", s / 86400),
                })
                .unwrap_or_default();
            if scan.running {
                ui.label("Scanning…");
            } else {
                ui.weak(format!("{found} found{age}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled_ui(idle, |ui| {
                        kit::icon_action(ui, "studio.audio.rescan", "Rescan plugins", Icon::Refresh)
                    })
                    .inner
                    .clicked()
                {
                    self.error = None;
                    if !engine.rescan.start(
                        engine.registry.clone(),
                        engine.helper.clone(),
                        engine.data_dir.clone(),
                    ) {
                        self.error = Some("Could not start the plugin scan".into());
                    }
                }
            });
        });
        let mut edit = None;
        ui.add_enabled_ui(idle, |ui| {
            if let Some(folders) = &self.folders {
                ScrollArea::vertical()
                    .id_salt("studio.folders")
                    .max_height(tokens::BUTTON_HEIGHT * 4.0)
                    .show(ui, |ui| {
                        for path in &folders.paths {
                            ui.horizontal(|ui| {
                                ui.label(Icon::Folder.text());
                                let count = folders
                                    .entries
                                    .iter()
                                    .filter(|e| e.path.parent() == Some(path))
                                    .count();
                                if folders.extra.contains(path)
                                    && kit::clicked_on(
                                        &kit::icon_action(
                                            ui,
                                            &format!("studio.audio.forget.{}", path.display()),
                                            "Remove extra folder",
                                            Icon::Close,
                                        ),
                                        path.clone(),
                                    )
                                {
                                    edit = Some((path.clone(), false));
                                }
                                ui.monospace(count.to_string());
                                let full = path.display().to_string();
                                let name = std::env::var_os("HOME")
                                    .and_then(|home| path.strip_prefix(home).ok())
                                    .map_or_else(
                                        || full.clone(),
                                        |short| format!("~/{}", short.display()),
                                    );
                                ui.add(egui::Label::new(&name).truncate())
                                    .on_hover_text(&full);
                            });
                        }
                    });
            }
            ui.horizontal_wrapped(|ui| {
                if kit::icon_action(
                    ui,
                    "studio.audio.add-folder",
                    "Add plugin folder",
                    Icon::Add,
                )
                .clicked()
                {
                    self.new = Some(String::new());
                }
                if let Some(folders) = &self.folders {
                    let blocked = &folders.blocked;
                    if blocked.is_empty() {
                        ui.weak("0 blocked");
                    } else {
                        let menu = ui.menu_button(format!("{} blocked", blocked.len()), |ui| {
                            ui.set_max_width(tokens::BROWSER_WIDTH);
                            ui.label("Blocked until the file changes");
                            ScrollArea::vertical()
                                .max_height(tokens::BUTTON_HEIGHT * 7.0)
                                .show(ui, |ui| {
                                    for entry in blocked {
                                        ui.separator();
                                        ui.label(entry.file.path.display().to_string());
                                        ui.weak(&entry.reason);
                                    }
                                });
                        });
                        probe::identify(&menu.response, "studio.audio.blocked");
                    }
                }
            });
            if let Some(path) = &mut self.new {
                let input = ui.add(
                    egui::TextEdit::singleline(path)
                        .hint_text("Full path to plugin folder")
                        .desired_width(f32::INFINITY),
                );
                probe::identify(&input, "studio.audio.folder");
                let cancel = ui
                    .horizontal(|ui| {
                        if kit::button(ui, "studio.audio.save-folder", "Add folder").clicked() {
                            edit = Some((PathBuf::from(path.as_str()), true));
                        }
                        kit::button(ui, "studio.audio.cancel-folder", "Cancel").clicked()
                    })
                    .inner;
                if cancel {
                    self.new = None;
                    self.error = None;
                }
            }
        });
        if let Some(edit) = edit {
            self.load(engine, Some(edit));
        }
        if let Some(why) = self
            .error
            .as_ref()
            .or_else(|| scan.last.as_ref()?.as_ref().err())
        {
            ui.colored_label(tokens::METER_HOT, why);
        } else if idle && self.folders.as_ref().is_some_and(|f| f.edited) {
            ui.label("Rescan to update the plugin list.");
        }
    }
}
