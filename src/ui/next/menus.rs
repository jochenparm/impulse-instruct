//! Application menus and the searchable keyboard reference.
use super::{
    Shell,
    kit::{
        self,
        shortcuts::{self, Action},
    },
    state::View,
    tokens,
};
use crate::{
    command::Command,
    conductor, projects,
    ui::{
        probe,
        projects::{Action as ProjectAction, Naming},
    },
};
use egui::{Context, Ui};

#[derive(Default)]
pub(super) struct ShortcutSheet {
    open: bool,
    focus_filter: bool,
    query: String,
}

impl ShortcutSheet {
    pub(super) fn show(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("help.shortcuts")).show(ctx, |ui| {
            ui.set_width(tokens::ASK_WIDTH.min(ctx.content_rect().width() - tokens::SPACE_XL));
            ui.heading("Keyboard shortcuts");
            let search =
                ui.add(egui::TextEdit::singleline(&mut self.query).hint_text("Filter shortcuts"));
            if std::mem::take(&mut self.focus_filter) {
                search.request_focus();
            }
            probe::identify(&search, "help.shortcuts.filter");
            let query = self.query.to_lowercase();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(ctx.content_rect().height() * 0.6)
                .show(ui, |ui| {
                    for group in shortcuts::GROUPS {
                        let mut rows = shortcuts::entries()
                            .filter(|e| {
                                e.group == group
                                    && e.key.is_some()
                                    && e.tip(ctx).to_lowercase().contains(&query)
                            })
                            .peekable();
                        if rows.peek().is_none() {
                            continue;
                        }
                        ui.strong(group);
                        for entry in rows {
                            ui.horizontal(|ui| {
                                let response = ui.label(entry.label);
                                probe::identify(&response, &format!("help.{}", entry.id));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        kit::keycap(ui, &ctx.format_shortcut(&entry.key.unwrap()));
                                    },
                                );
                            });
                        }
                    }
                });
            if kit::button(ui, "help.shortcuts.close", "Close").clicked() {
                ui.close();
            }
        });
        if modal.should_close() {
            self.open = false;
        }
    }
}

impl Shell {
    fn available(
        &self,
        action: Action,
        view: &conductor::View,
        projects: Option<&projects::Handle>,
    ) -> bool {
        match action {
            Action::Copy => self.workspace.can_copy_selection(view),
            Action::Paste => self.workspace.can_paste_selection(view),
            Action::Undo => view.undo.is_some(),
            Action::Redo => view.redo.is_some(),
            Action::Detail => {
                self.window.view.supports_detail() && self.detail_target(view).is_some()
            }
            Action::Mixer => self.window.view.supports_detail(),
            Action::Browser => self.window.view != View::Stage,
            Action::New | Action::Open | Action::DuplicateProject | Action::Checkpoint => projects
                .is_some_and(|p| {
                    self.projects.ready(p)
                        && (action != Action::Checkpoint
                            || p.status().checkpoint_refusal().is_none())
                }),
            _ => true,
        }
    }

    fn perform(
        &mut self,
        ctx: &Context,
        action: Action,
        view: &conductor::View,
        projects: Option<&projects::Handle>,
    ) {
        if !self.available(action, view, projects) {
            return;
        }
        let handle = &self.workspace.handle;
        let project = &view.session.project;
        match action {
            Action::New | Action::Open | Action::Checkpoint | Action::DuplicateProject => {
                if let Some(projects) = projects {
                    let request = match action {
                        Action::New => ProjectAction::New,
                        Action::Open => ProjectAction::List,
                        Action::Checkpoint => ProjectAction::Name(Naming::Checkpoint),
                        _ => ProjectAction::Name(Naming::Duplicate),
                    };
                    self.projects.request(ctx, projects, request);
                }
            }
            Action::Copy => {
                self.workspace.copy_selection(view);
            }
            Action::Paste => {
                self.workspace.paste_selection(view);
            }
            Action::Undo => drop(handle.undo()),
            Action::Redo => drop(handle.redo()),
            Action::AddTrack => handle.user(
                "Add track",
                Command::AddTrack {
                    name: format!("Track {}", project.tracks.len() + 1),
                    role: None,
                },
            ),
            Action::AddScene => handle.user(
                "Add scene",
                Command::AddScene {
                    name: format!("Scene {}", project.scenes.len() + 1),
                },
            ),
            Action::PlayStop => {
                if view.session.perf.playing {
                    handle.user("Stop", Command::Stop);
                } else {
                    handle.user("Play", Command::Play);
                }
            }
            Action::SwitchView => {
                self.window.view = if self.window.view == View::Scenes {
                    View::Timeline
                } else {
                    View::Scenes
                }
            }
            Action::Detail => {
                self.window.detail = !self.window.detail;
                if self.window.detail {
                    self.window.mixer = false;
                }
            }
            Action::Mixer => {
                self.window.mixer = !self.window.mixer;
                if self.window.mixer {
                    self.window.detail = false;
                }
            }
            Action::Browser => self.window.browser = !self.window.browser,
            Action::Export | Action::Midi => {
                self.window.browser = true;
                if self.window.view == View::Stage {
                    self.window.view = View::Scenes;
                }
                self.workspace
                    .browser
                    .open_files(action == Action::Midi, &self.workspace.engine);
            }
            Action::AudioSetup => {
                self.workspace.studio.open_audio();
                self.window.view = View::Studio;
            }
            Action::Shortcuts => {
                self.sheet.query.clear();
                self.sheet.open = true;
                self.sheet.focus_filter = true;
            }
        }
    }

    pub(super) fn menus(
        &mut self,
        ui: &mut Ui,
        view: &conductor::View,
        projects: Option<&projects::Handle>,
    ) {
        let ctx = ui.ctx().clone();
        if !self.sheet.open
            && !self.projects.has_dialog()
            && ctx.memory(|memory| memory.top_modal_layer().is_none())
            && !ctx.text_edit_focused()
            && !egui::Popup::is_any_open(&ctx)
        {
            for action in shortcuts::pressed(&ctx, |text| self.workspace.clipboard.owns_text(text))
            {
                self.perform(&ctx, action, view, projects);
            }
        }
        egui::MenuBar::new().ui(ui, |ui| {
            for group in shortcuts::GROUPS {
                let menu = ui.menu_button(group, |ui| {
                    for entry in shortcuts::entries().filter(|e| e.group == group) {
                        if entry.item(ui, self.available(entry.action, view, projects)) {
                            self.perform(&ctx, entry.action, view, projects);
                        }
                    }
                });
                probe::identify(
                    &menu.response,
                    &format!("menu.{}", group.to_ascii_lowercase()),
                );
            }
        });
    }
}
