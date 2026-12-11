//! The second window. The conductor owns the project and playback in either shell.
mod ask;
mod band;
mod browser;
mod detail;
pub(crate) mod devices;
mod gallery;
mod history;
pub mod kit;
mod layout;
mod persistence;
mod scenes;
mod stage;
pub mod state;
mod studio;
mod style;
mod timeline;
pub mod tokens;
mod transport;

use super::{CONSOLE_POLL, PLAYING_FRAME, projects::Projects};
use crate::{
    agent,
    api::EngineApi,
    command::Command,
    conductor,
    model::{ClipId, TrackId},
};
use egui::{Key, Modifiers, Panel};
use state::{View, WindowState};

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
    selection: Selection,
    editors: detail::Editors,
    gallery: gallery::Gallery,
    studio: studio::Studio,
    timeline: timeline::Timeline,
    browser: browser::Browser,
    devices: detail::Devices,
}

pub struct Shell {
    workspace: Workspace,
    window: WindowState,
    file: persistence::WindowFile,
    projects: Projects,
    epoch: u64,
    previous_input_held: bool,
    transport: transport::Transport,
    ask: ask::Ask,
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
                selection: Selection::None,
                editors: detail::Editors::default(),
                gallery: gallery::Gallery::default(),
                studio: studio::Studio::default(),
                timeline: timeline::Timeline::default(),
                browser: browser::Browser::default(),
                devices: Default::default(),
            },
            window,
            file: persistence::WindowFile::new(window),
            projects: Projects::default(),
            epoch,
            previous_input_held: false,
            transport: transport::Transport::default(),
            ask: ask::Ask::default(),
            api,
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context, playing: bool) {
        if self.projects.has_dialog() || ctx.text_edit_focused() || egui::Popup::is_any_open(ctx) {
            return;
        }
        let handle = &self.workspace.handle;
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)) {
            drop(handle.redo());
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
            drop(handle.undo());
        }
        // Holding Space plays once. Consume repeat events as well so a focused
        // button cannot activate again on the same keystroke.
        let press = ctx.input(|i| {
            i.events.iter().any(|e| {
                matches!(e, egui::Event::Key {
            key: Key::Space, repeat: false, pressed: true, modifiers, ..
        } if modifiers.is_none())
            })
        });
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) && press {
            if playing {
                handle.user("Stop", Command::Stop);
            } else {
                handle.user("Play", Command::Play);
            }
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
            self.window.view = if self.window.view == View::Scenes {
                View::Timeline
            } else {
                View::Scenes
            };
        }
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

impl eframe::App for Shell {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let view = self.workspace.handle.view();
        let changed = self.epoch != view.epoch();
        if changed {
            self.epoch = view.epoch();
            self.workspace.handle = self.workspace.handle.in_epoch(self.epoch);
            self.workspace.selection = Selection::None;
            self.workspace.timeline = timeline::Timeline::default();
            self.workspace.browser.reset(&self.workspace.engine);
            self.workspace.devices = Default::default();
            self.projects.reset_project();
            self.workspace.studio.reset_project();
            self.ask = Default::default();
            self.transport = Default::default();
            root.ctx().stop_dragging();
            egui::Popup::close_all(root.ctx());
            root.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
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
            self.shortcuts(root.ctx(), playing);
            Panel::top("next.header").show(root, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let project_activity = projects.as_ref().map(|p| self.projects.menu(ui, p));
                    self.transport.show(ui, &self.workspace.handle, &view);
                    ui.add_enabled_ui(!self.projects.has_dialog(), |ui| {
                        self.ask.show(ui, &self.workspace)
                    });
                    history::show(ui, &self.workspace.handle, &view);
                    let audio = self.workspace.engine.audio.info().map_or_else(
                        || "Audio off".into(),
                        |a| {
                            let frames = a.frames.map_or_else(|| "auto".into(), |n| n.to_string());
                            format!("{} Hz · {} frames", a.sample_rate, frames)
                        },
                    );
                    if kit::button(ui, "engine.status", &audio)
                        .on_hover_text(format!(
                            "Audio setup · {}",
                            self.api.as_deref().unwrap_or("API off")
                        ))
                        .clicked()
                    {
                        self.workspace.studio.open_audio();
                        self.window.view = View::Studio;
                    }
                    if let Some(activity) = project_activity {
                        activity.show(ui);
                    }
                });
                ui.horizontal(|ui| {
                    for (id, name, open) in [
                        ("layout.panel.browser", "Browser", &mut self.window.browser),
                        ("layout.panel.detail", "Detail", &mut self.window.detail),
                        ("layout.panel.band", "Band", &mut self.window.band),
                    ] {
                        if kit::pill(ui, id, name, *open).clicked() {
                            *open = !*open;
                        }
                    }
                });
            });
            layout::show(
                root,
                &mut self.window,
                &mut self.workspace,
                &mut self.projects,
                &view,
            );
            self.workspace.devices.finish(root, &self.workspace.handle);
        }
        if let Some(projects) = projects {
            self.projects.guard_close(root.ctx(), &projects);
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
