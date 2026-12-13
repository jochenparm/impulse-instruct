//! Application menus and the searchable keyboard reference.
use super::{
    Shell,
    kit::{
        self,
        shortcuts::{self, Action},
    },
    selection::Items,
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
    pub(super) open: bool,
    focus_filter: bool,
    query: String,
}

impl ShortcutSheet {
    pub(super) fn show(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }
        let id = egui::Id::unique("help.shortcuts");
        let bounds = ctx.content_rect();
        let top = bounds.height() * 0.06;
        let area =
            egui::Modal::default_area(id).anchor(egui::Align2::CENTER_TOP, egui::Vec2::Y * top);
        let modal = egui::Modal::new(id)
            .area(area)
            .backdrop_color(tokens::SHORTCUT_SCRIM)
            .frame(super::style::panel().inner_margin(tokens::SPACE_LG as i8))
            .show(ctx, |ui| {
                // Area starts with its previous height. Let the list measure against
                // the window even when the previous filter returned a single row.
                ui.set_max_height(bounds.bottom() - ui.cursor().top());
                ui.spacing_mut().scroll.floating = false;
                ui.set_width(
                    tokens::SHORTCUT_SHEET_WIDTH.min(bounds.width() - tokens::SPACE_XXXL * 2.0),
                );
                ui.heading("Keyboard shortcuts");
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Filter shortcuts")
                        .desired_width(ui.available_width()),
                );
                if std::mem::take(&mut self.focus_filter) {
                    search.request_focus();
                }
                probe::identify(&search, "help.shortcuts.filter");
                let query = self.query.to_lowercase();
                let groups: Vec<_> = shortcuts::SHEET_GROUPS
                    .iter()
                    .filter_map(|&group| {
                        let rows: Vec<_> = shortcuts::bindings(group)
                            .map(|binding| (binding, binding.keycap(ctx)))
                            .filter(|(e, key)| {
                                format!("{} {key} {}", e.label, e.key.logical_key.name())
                                    .to_lowercase()
                                    .contains(&query)
                            })
                            .collect();
                        (!rows.is_empty()).then_some((group, rows))
                    })
                    .collect();
                let two_columns =
                    groups.len() > 1 && ui.available_width() >= 2.0 * tokens::SHORTCUT_COLUMN_WIDTH;
                let bottom = tokens::ROW_HEIGHT + tokens::SPACE_XXXL;
                let room = (bounds.bottom() - ui.cursor().top() - bottom).max(tokens::ROW_HEIGHT);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height(room)
                    .show(ui, |ui| {
                        if groups.is_empty() {
                            ui.weak("No matching shortcuts");
                        } else {
                            let count = if two_columns { 2 } else { 1 };
                            ui.columns(count, |columns| {
                                for (name, rows) in &groups {
                                    let right = two_columns
                                        && columns[1].cursor().top() < columns[0].cursor().top();
                                    Self::group(&mut columns[usize::from(right)], name, rows);
                                }
                            });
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
    fn group(ui: &mut Ui, name: &str, rows: &[(shortcuts::Binding, String)]) {
        super::style::inner_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong(name);
            // These are labels and keycaps, so they don't need a full button hit area.
            ui.spacing_mut().interact_size.y = tokens::SHORTCUT_ROW_HEIGHT;
            for (entry, keys) in rows {
                ui.horizontal(|ui| {
                    let label = ui.label(entry.label);
                    probe::identify(&label, &format!("help.{}", entry.id));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        kit::keycap(ui, keys);
                    });
                });
            }
        });
    }
}

impl Shell {
    fn note_target_visible(&self) -> bool {
        self.window.view.supports_detail()
            && self.window.detail
            && self.workspace.editors.shows_notes()
            && self.workspace.selection.has_notes()
    }

    fn available(
        &self,
        action: Action,
        view: &conductor::View,
        projects: Option<&projects::Handle>,
    ) -> bool {
        match action {
            Action::Automation => self.window.view == View::Timeline,
            Action::Notes(_) => self.note_target_visible(),
            Action::SelectNotes => {
                self.window.detail
                    && self.window.view.supports_detail()
                    && self.workspace.editors.shows_notes()
                    && matches!(self.detail_target(view), Some(super::Selection::Clip(..)))
            }
            Action::Duplicate => {
                self.note_target_visible()
                    || (matches!(
                        (self.window.view, &self.workspace.selection.items),
                        (View::Scenes, Items::Clips(_))
                            | (View::Timeline, Items::Placements(_) | Items::Time { .. })
                    ) && super::clipboard::Clipboard::can_duplicate(
                        view.project_at(self.workspace.handle.clock().1),
                        &self.workspace.selection,
                    ))
            }
            Action::Draw | Action::Grid(_) => {
                self.window.detail
                    && self.window.view.supports_detail()
                    && matches!(self.detail_target(view), Some(super::Selection::Clip(..)))
                    && self.workspace.editors.piano_roll()
            }
            Action::Split | Action::Join => {
                self.window.view == View::Timeline
                    && self.workspace.placement_plan(view, action).is_some()
            }
            Action::Create(item) => self.workspace.can_create(item, self.window.view, view),
            Action::Group => {
                self.window.view.supports_detail()
                    && self
                        .workspace
                        .selection
                        .group_targets(view.project_at(self.workspace.handle.clock().1))
                        .is_some()
            }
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
            Action::Split | Action::Join => {
                if let Some(plan) = self.workspace.placement_plan(view, action) {
                    self.workspace.timeline.arrange(
                        handle,
                        view.epoch(),
                        &self.workspace.selection,
                        plan,
                    );
                }
            }
            Action::Draw => self.workspace.editors.toggle_draw(),
            Action::Grid(change) => self.workspace.editors.adjust_grid(change),
            Action::SelectNotes => {
                let selection = &mut self.workspace.selection;
                let project = view.project_at(handle.clock().1);
                if let super::Selection::Clip(track, id) = selection.focus
                    && let Some((_, clip)) = project.clip(id)
                    && let Some(first) = clip.notes.first()
                {
                    selection.notes(
                        track,
                        id,
                        first.start,
                        clip.notes.iter().map(|n| n.id).collect(),
                    );
                }
            }
            Action::Duplicate if !self.note_target_visible() => {
                self.workspace.clipboard.duplicate_at(
                    handle,
                    view.epoch(),
                    view.project_at(handle.clock().1),
                    &self.workspace.selection,
                )
            }
            Action::Notes(_) | Action::Duplicate => self.notes.run(
                action,
                handle,
                view.epoch(),
                view.project_at(handle.clock().1),
                &self.workspace.selection,
                self.workspace.editors.note_step(),
            ),
            Action::Undo => drop(handle.undo()),
            Action::Redo => drop(handle.redo()),
            Action::Create(item) => self.workspace.create(ctx, view, item),
            Action::Group => self.workspace.group_tracks(view),
            Action::PlayStop => {
                if view.session.perf.playing {
                    handle.user("Stop", Command::Stop);
                } else {
                    handle.user("Play", Command::Play);
                }
            }
            Action::Automation => self
                .workspace
                .timeline
                .toggle_automation(view.project_at(handle.clock().1)),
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
            && !self.notes.is_open()
            && !self.projects.has_dialog()
            && ctx.memory(|memory| memory.top_modal_layer().is_none())
            && !ctx.text_edit_focused()
            && !egui::Popup::is_any_open(&ctx)
        {
            for action in shortcuts::pressed(
                &ctx,
                |action| self.available(action, view, projects),
                |text| self.workspace.clipboard.owns_text(text),
            ) {
                self.perform(&ctx, action, view, projects);
                if self.sheet.open || self.notes.is_open() {
                    break;
                }
            }
        }
        egui::MenuBar::new().ui(ui, |ui| {
            for group in shortcuts::GROUPS {
                let menu = ui.menu_button(group, |ui| {
                    if group == "Create" {
                        self.workspace
                            .create_menu(ui, self.window.view, view, "menu");
                        return;
                    }
                    for entry in shortcuts::entries()
                        .filter(|e| e.group == group && !matches!(e.action, Action::Notes(_)))
                    {
                        let button =
                            entry.button(ui, self.available(entry.action, view, projects), "menu");
                        let clicked = match entry.action {
                            Action::Split | Action::Join | Action::Duplicate | Action::Group => {
                                let project = view.project_at(self.workspace.handle.clock().1);
                                kit::clicked_on(
                                    &button,
                                    (
                                        view.epoch(),
                                        project.rev,
                                        entry.action,
                                        self.workspace.selection.clone(),
                                    ),
                                )
                            }
                            _ => button.clicked(),
                        };
                        if clicked {
                            ui.close();
                            self.perform(&ctx, entry.action, view, projects);
                        }
                    }
                    if group == "View" {
                        let button = ui.checkbox(&mut self.window.mixer_devices, "Mixer devices");
                        probe::identify(&button, "menu.view.mixer_devices");
                        if button.changed() {
                            ui.close();
                        }
                    }
                    if group == "Edit"
                        && let Some(action) =
                            shortcuts::note_items(ui, self.note_target_visible(), "menu")
                    {
                        self.perform(&ctx, action, view, projects);
                    }
                });
                probe::identify(
                    &menu.response,
                    &format!("menu.{}", group.to_ascii_lowercase()),
                );
            }
            if ctx.content_rect().width() < tokens::RECORD_INLINE_WIDTH {
                ui.add_space(tokens::SPACE_XL);
                ui.add_enabled_ui(
                    !self.sheet.open && !self.notes.is_open() && !self.projects.has_dialog(),
                    |ui| {
                        self.transport.recording.show(
                            ui,
                            &self.workspace.handle,
                            view,
                            &self.workspace.selection,
                            (
                                self.window.view,
                                self.workspace.timeline.record_options(view),
                            ),
                        );
                    },
                );
            }
        });
    }
}
