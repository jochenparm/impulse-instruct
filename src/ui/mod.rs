//! The main window.  The layout is a DAW's: transport bar on top, track list
//! on the left, arrangement in the middle, mixer below, and a side panel with
//! the agents and the console.  Changes go to the conductor as the user's
//! transactions; what is shown comes from its published view.

pub mod icon;
pub mod theme;
pub mod widgets;

use std::time::Duration;

use egui::{CentralPanel, Frame, Margin, Panel, RichText, ScrollArea};

use crate::command::Command;
use crate::command::digest::position;
use crate::conductor::Handle;
use crate::console;

/// How often the window looks for new console lines while idle.
const CONSOLE_POLL: Duration = Duration::from_millis(250);
/// How often the position display updates while playing.
const PLAYING_FRAME: Duration = Duration::from_millis(33);

pub struct Shell {
    /// Where the HTTP API listens; `None` when it is off.
    api: Option<String>,
    handle: Handle,
    /// Console lines seen at the last repaint.
    console_seen: u64,
}

impl Shell {
    pub fn new(cc: &eframe::CreationContext<'_>, api: Option<String>, handle: Handle) -> Self {
        theme::apply(&cc.egui_ctx);
        Self {
            api,
            handle,
            console_seen: 0,
        }
    }

    fn transport(&mut self, ui: &mut egui::Ui) {
        let view = self.handle.view();
        let tempo = view.session.project.tempo;
        let playing = view.session.perf.playing;
        let (_, tick) = self.handle.clock();
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("KAPELLMEISTER").strong().color(theme::CHALK));
            ui.add_space(16.0);
            let mut play = playing;
            if widgets::button_emboss(ui, "PLAY", &mut play) {
                self.handle.user("Play", Command::Play);
            }
            let mut stop = !playing;
            if widgets::button_emboss(ui, "STOP", &mut stop) {
                self.handle.user("Stop", Command::Stop);
            }
            ui.add_space(12.0);
            theme::screen_chip(ui, theme::VOID, |ui| {
                ui.label(RichText::new(format!("{:.1} BPM", tempo.bpm)).color(theme::HAZE));
            });
            theme::screen_chip(ui, theme::VOID, |ui| {
                ui.label(RichText::new(format!("{}/{}", tempo.num, tempo.den)).color(theme::HAZE));
            });
            theme::screen_chip(ui, theme::VOID, |ui| {
                let at = position(tick.max(0.0) as u64, tempo.bar_ticks());
                ui.label(RichText::new(at).color(theme::HAZE));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let api = match &self.api {
                    Some(addr) => format!("API {addr}"),
                    None => "API off".to_string(),
                };
                ui.label(RichText::new(api).color(theme::SMOKE));
                ui.add_space(8.0);
                ui.label(RichText::new("no audio engine").color(theme::ASH));
            });
        });
    }

    fn side(&mut self, ui: &mut egui::Ui) {
        widgets::section_header(ui, "AGENTS");
        ui.label(RichText::new("No agents.").color(theme::ASH));
        ui.add_space(8.0);
        widgets::section_header(ui, "CONSOLE");
        let lines = console::lines();
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &lines {
                    ui.label(
                        RichText::new(&line.text)
                            .monospace()
                            .color(level_color(line.level)),
                    );
                }
            });
    }
}

/// Brighter means more urgent; the palette stays grey.
fn level_color(level: log::Level) -> egui::Color32 {
    match level {
        log::Level::Error => theme::GHOST,
        log::Level::Warn => theme::CHALK,
        log::Level::Info => theme::FOG,
        log::Level::Debug => theme::SMOKE,
        log::Level::Trace => theme::ASH,
    }
}

/// A pane with a heading and one line saying it is empty.
fn empty_pane(ui: &mut egui::Ui, title: &str, note: &str) {
    widgets::section_header(ui, title);
    ui.label(RichText::new(note).color(theme::ASH));
}

impl Shell {
    /// Ctrl+Z undoes, Ctrl+Shift+Z redoes.
    fn shortcuts(&self, ctx: &egui::Context) {
        let (undo, redo) = ctx.input(|i| {
            let z = i.modifiers.command && i.key_pressed(egui::Key::Z);
            (z && !i.modifiers.shift, z && i.modifiers.shift)
        });
        if undo {
            drop(self.handle.undo());
        }
        if redo {
            drop(self.handle.redo());
        }
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let seen = console::pushed();
        if seen != self.console_seen {
            self.console_seen = seen;
            root.ctx().request_repaint();
        }
        let (playing, _) = self.handle.clock();
        root.ctx()
            .request_repaint_after(if playing { PLAYING_FRAME } else { CONSOLE_POLL });
        self.shortcuts(root.ctx());

        let bar = Frame::NONE
            .fill(theme::VOID)
            .inner_margin(Margin::symmetric(8, 4));
        let pane = Frame::NONE.fill(theme::DEEP).inner_margin(Margin::same(6));
        Panel::top("transport")
            .frame(bar)
            .exact_size(36.0)
            .show(root, |ui| self.transport(ui));
        Panel::right("side")
            .frame(pane)
            .resizable(true)
            .default_size(380.0)
            .show(root, |ui| self.side(ui));
        Panel::bottom("mixer")
            .frame(pane)
            .resizable(true)
            .default_size(180.0)
            .show(root, |ui| empty_pane(ui, "MIXER", "No tracks."));
        Panel::left("tracks")
            .frame(pane)
            .resizable(true)
            .default_size(220.0)
            .show(root, |ui| empty_pane(ui, "TRACKS", "No tracks."));
        CentralPanel::default()
            .frame(Frame::NONE.fill(theme::VOID).inner_margin(Margin::same(6)))
            .show(root, |ui| {
                empty_pane(ui, "ARRANGEMENT", "Nothing arranged.")
            });
    }
}
