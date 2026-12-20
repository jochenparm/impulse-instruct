//! The second window. The conductor owns the project and playback in either shell.
mod ask;
mod audio;
mod band;
mod browser;
mod clip_meter;
mod clipboard;
mod context;
mod detail;
pub(crate) mod devices;
mod freeze;
mod gallery;
mod groups;
mod history;
mod inputs;
pub mod kit;
mod layout;
mod menus;
mod notes;
mod persistence;
mod preview;
mod scenes;
#[cfg(test)]
mod screen_tests;
mod selection;
pub(super) mod sidechain;
mod stage;
pub mod state;
mod studio;
pub(super) mod style;
mod time_axis;
mod timeline;
pub mod tokens;
mod top;
mod track_drop;
mod transport;
mod waveform;
mod writing;

use super::{CONSOLE_POLL, PLAYING_FRAME, projects::Projects};
use crate::{
    agent,
    api::EngineApi,
    conductor,
    model::{ClipId, TrackId},
};
use egui::Panel;
use state::WindowState;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    #[default]
    None,
    Track(TrackId),
    Clip(TrackId, ClipId),
}

struct Workspace {
    handle: conductor::Handle,
    engine: EngineApi,
    agent: agent::Handle,
    selection: selection::EditSelection,
    groups: groups::Groups,
    clipboard: clipboard::Clipboard,
    editors: detail::Editors,
    gallery: gallery::Gallery,
    studio: studio::Studio,
    timeline: timeline::Timeline,
    browser: browser::Browser,
    devices: detail::Devices,
    band: band::Band,
}

pub struct Shell {
    workspace: Workspace,
    window: WindowState,
    file: persistence::WindowFile,
    projects: Projects,
    epoch: u64,
    previous_input_held: bool,
    last_detail_target: Option<Selection>,
    transport: transport::Transport,
    ask: ask::Line,
    sheet: menus::ShortcutSheet,
    notes: notes::Actions,
    render: freeze::Render,
    api: Option<String>,
}

impl Shell {
    pub fn new(
        ctx: egui::Context,
        api: Option<String>,
        handle: conductor::Handle,
        engine: EngineApi,
        agent: agent::Handle,
    ) -> Self {
        kit::font::install(&ctx);
        style::install(&ctx);
        let window = WindowState::load(&engine.data_dir);
        handle.on_project_opened(move || ctx.request_repaint());
        let epoch = handle.view().epoch();
        Self {
            workspace: Workspace {
                handle: handle.in_epoch(epoch),
                engine,
                agent,
                selection: Default::default(),
                groups: Default::default(),
                clipboard: Default::default(),
                editors: detail::Editors::default(),
                gallery: gallery::Gallery::default(),
                studio: studio::Studio::default(),
                timeline: timeline::Timeline::default(),
                browser: browser::Browser::default(),
                devices: Default::default(),
                band: Default::default(),
            },
            window,
            file: persistence::WindowFile::new(window),
            projects: Projects::default(),
            epoch,
            previous_input_held: false,
            last_detail_target: None,
            transport: transport::Transport::default(),
            ask: ask::Line::default(),
            sheet: Default::default(),
            notes: Default::default(),
            render: Default::default(),
            api,
        }
    }

    fn detail_target(&self, view: &conductor::View) -> Option<Selection> {
        use selection::Items;
        let selection = &self.workspace.selection;
        let project = view.project_at(self.workspace.handle.clock().1);
        match &selection.items {
            Items::Time { .. } => return None,
            Items::Clips(cells) if cells.len() != 1 => return None,
            Items::Placements(placements) if placements.len() != 1 => return None,
            Items::None if selection.cursor.is_some() => return None,
            _ => {}
        }
        match selection.focus {
            Selection::Track(id) if project.track(id).is_some() => Some(selection.focus),
            Selection::Clip(track, id)
                if project.clip(id).is_some_and(|(owner, _)| owner.id == track) =>
            {
                Some(selection.focus)
            }
            _ => None,
        }
    }

    fn follow_detail(&mut self, view: &conductor::View) {
        let target = self.detail_target(view);
        if target.is_none() {
            self.window.detail = false;
        } else if target != self.last_detail_target && !self.window.mixer {
            self.window.detail = true;
        }
        if self.window.detail {
            self.window.mixer = false;
        }
        self.last_detail_target = target;
    }

    fn write_window(&mut self, closing: bool) {
        self.file.flush(
            self.window,
            &self.workspace.engine.data_dir,
            std::time::Instant::now(),
            closing,
        );
    }
}

fn cancel_project_drag(ctx: &egui::Context) {
    ctx.stop_dragging();
    egui::DragAndDrop::clear_payload(ctx);
}

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        self.ask.observe_window(input);
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let view = self.workspace.handle.view();
        if let Some(stats) = &self.workspace.engine.stats {
            self.workspace.studio.sample_load(stats.line().load);
        }
        let changed = self.epoch != view.epoch();
        if changed {
            self.epoch = view.epoch();
            self.workspace.handle = self.workspace.handle.in_epoch(self.epoch);
            self.workspace.selection.clear();
            self.workspace.groups = Default::default();
            self.last_detail_target = None;
            self.workspace.clipboard.reset_feedback();
            self.notes = Default::default();
            self.render = Default::default();
            self.workspace.editors = Default::default();
            self.workspace.timeline = timeline::Timeline::default();
            self.workspace.browser.reset(&self.workspace.engine);
            self.workspace.devices = Default::default();
            self.workspace.band = Default::default();
            self.projects.reset_project();
            self.workspace.studio.reset_project();
            self.ask = self.ask.reopened();
            self.transport = Default::default();
            cancel_project_drag(root.ctx());
            egui::Popup::close_all(root.ctx());
            root.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        self.workspace.timeline.refresh_selection(
            &view,
            self.workspace.handle.clock().1,
            &mut self.workspace.selection,
            &mut self.window,
        );
        if self.workspace.clipboard.finish_duplicate(
            view.project_at(self.workspace.handle.clock().1),
            &mut self.workspace.selection,
        ) {
            self.workspace
                .timeline
                .follow_placement(&self.workspace.selection);
        }
        self.follow_detail(&view);
        super::discard_previous_input(root, changed, &mut self.previous_input_held);
        let playing = view.session.perf.playing;
        root.ctx()
            .request_repaint_after(if playing { PLAYING_FRAME } else { CONSOLE_POLL });
        let projects = self
            .workspace
            .engine
            .projects
            .as_ref()
            .map(|p| p.in_epoch(self.epoch));
        if self.workspace.gallery.open {
            self.workspace.gallery.show(root);
        } else {
            Panel::top("window.menu").show(root, |ui| self.menus(ui, &view, projects.as_ref()));
            // The modal owns this frame's input, including keys held across frames.
            // Raw shortcuts in the panels must not see it before the modal widgets do.
            let modal_input = (self.sheet.open || self.notes.is_open()).then(|| {
                root.input_mut(|input| {
                    (
                        std::mem::take(&mut input.events),
                        std::mem::take(&mut input.keys_down),
                    )
                })
            });
            let frame = style::panel().inner_margin(egui::Margin::symmetric(
                tokens::SPACE_LG as i8,
                tokens::SPACE_XS as i8,
            ));
            // The panel's size includes its frame, the rows do not.
            Panel::top("next.header")
                .exact_size(tokens::TOP_HEIGHT + frame.total_margin().sum().y)
                .frame(frame)
                .show(root, |ui| self.header(ui, &view, projects.as_ref()));
            context::begin(root.ctx(), &view, &self.workspace);
            layout::show(
                root,
                &mut self.window,
                &mut self.workspace,
                &mut self.projects,
                &view,
            );
            context::finish(root.ctx(), &mut self.workspace, &view, &mut self.notes);
            self.workspace.devices.finish(root, &self.workspace.handle);
            writing::finish(root, &self.workspace.handle);
            if let Some((events, held)) = modal_input {
                root.input_mut(|input| {
                    input.events = events;
                    input.keys_down = held;
                });
            }
        }
        if self
            .workspace
            .editors
            .finish(self.workspace.handle.shared())
        {
            root.ctx().request_repaint();
        }
        self.sheet.show(root.ctx());
        self.notes.show(root.ctx(), &mut self.workspace, &view);
        self.workspace.clipboard.finish(root.ctx());
        self.workspace.groups.finish(
            root.ctx(),
            &self.workspace.handle,
            &mut self.workspace.selection,
        );
        self.render
            .finish(root.ctx(), &self.workspace.handle, projects.as_ref());
        if let Some(projects) = projects {
            self.projects.show_dialog(root.ctx(), &projects, self.epoch);
        }
        if !root.input(|i| i.pointer.any_down()) {
            self.write_window(false);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.write_window(true);
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;
    use egui::{Context, Event, PointerButton, Pos2, RawInput, Sense, pos2, vec2};
    use state::DragPayload;

    #[test]
    fn held_browser_plugin_cannot_drop_after_a_project_switch() {
        let ctx = Context::default();
        let (handle, _ports, _) =
            conductor::spawn(crate::command::Session::default(), Box::new(|_| true));
        let mut epoch = handle.view().epoch();
        let mut delivered = None;
        let mut draw = |events: Vec<Event>| {
            let raw = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let visible = handle.view().epoch();
                if visible != epoch {
                    cancel_project_drag(ui.ctx());
                    epoch = visible;
                }
                ui.horizontal(|ui| {
                    let (_, source) = ui.allocate_exact_size(vec2(90.0, 80.0), Sense::drag());
                    source.dnd_set_drag_payload(DragPayload::Plugin("clap:source".into()));
                    let (_, target) = ui.allocate_exact_size(vec2(90.0, 80.0), Sense::hover());
                    if let Some(payload) = target.dnd_release_payload::<DragPayload>() {
                        delivered = Some(payload);
                    }
                });
            });
            out.textures_delta.clear();
        };
        let source = pos2(45.0, 40.0);
        let target = pos2(140.0, 40.0);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        draw(vec![]);
        draw(vec![Event::PointerMoved(source), button(source, true)]);
        draw(vec![Event::PointerMoved(target)]);
        assert!(egui::DragAndDrop::has_payload_of_type::<DragPayload>(&ctx));
        handle
            .open(
                crate::command::Session::default(),
                vec![],
                crate::command::Author::Api,
                "Replace project",
            )
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        draw(vec![]);
        draw(vec![button(target, false)]);
        assert!(delivered.is_none());
    }
}
