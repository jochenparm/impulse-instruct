//! The main window.  The layout is a DAW's: transport bar on top, track list
//! on the left, arrangement in the middle, mixer below, and a side panel with
//! the agents and the console.  Changes go to the conductor as the user's
//! transactions; what is shown comes from its published view.

pub(crate) mod automation;
mod bounce;
pub mod devices;
pub mod icon;
pub(crate) mod instrument;
mod meters;
mod midi_file;
mod midi_panel;
mod mixer;
pub mod mixer_routing;
mod modulators;
pub mod monitor;
pub mod next;
pub(crate) mod piano_roll;
pub mod probe;
pub mod producer;
mod projects;
pub mod routing;
mod scenes;
pub(crate) mod step_grid;
pub mod theme;
mod timeline;
mod tracks;
pub mod widgets;

use std::time::Duration;

use egui::{CentralPanel, Frame, Margin, Panel, RichText, ScrollArea};

use crate::command::digest::position;
use crate::command::{At, Author, Command, Transaction};
use crate::conductor::Handle;
use crate::console;

/// How often the window looks for new console lines while idle.
const CONSOLE_POLL: Duration = Duration::from_millis(250);
/// How often the position display updates while playing.
const PLAYING_FRAME: Duration = Duration::from_millis(33);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Editor {
    Piano,
    Automation,
    Steps,
    Scenes,
    Timeline,
    Monitor,
    MixerRouting,
    MidiRouting,
    Devices,
}

pub struct Shell {
    /// Where the HTTP API listens; `None` when it is off.
    api: Option<String>,
    handle: Handle,
    engine: crate::api::EngineApi,
    projects: projects::Projects,
    epoch: u64,
    previous_input_held: bool,
    instrument: instrument::Panel,
    /// Console lines seen at the last repaint.
    console_seen: u64,
    tempo_drag: Option<f64>,
    meter_drag: Option<u8>,
    swing_drag: Option<f64>,
    tracks: tracks::Tracks,
    monitor: monitor::MonitorPanel,
    mixer: mixer::Mixer,
    mixer_routing: mixer_routing::MixerRouting,
    midi_routing: routing::Routing,
    devices: devices::Devices,
    roll: piano_roll::PianoRoll,
    automation: automation::Lane,
    producer: producer::ProducerPanel,
    editor: Editor,
    scenes: scenes::Scenes,
    timeline: timeline::Timeline,
    steps: step_grid::Steps,
}

impl Shell {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        api: Option<String>,
        handle: Handle,
        engine: crate::api::EngineApi,
        agent: crate::agent::Handle,
    ) -> Self {
        theme::apply(&cc.egui_ctx);
        let epoch = handle.view().epoch();
        Self {
            api,
            handle: handle.in_epoch(epoch),
            engine,
            projects: Default::default(),
            epoch,
            previous_input_held: false,
            instrument: Default::default(),
            console_seen: 0,
            tempo_drag: None,
            meter_drag: None,
            swing_drag: None,
            tracks: Default::default(),
            monitor: Default::default(),
            mixer: Default::default(),
            mixer_routing: Default::default(),
            midi_routing: Default::default(),
            devices: Default::default(),
            roll: Default::default(),
            automation: Default::default(),
            producer: producer::ProducerPanel::new(agent),
            editor: Editor::Piano,
            scenes: Default::default(),
            timeline: Default::default(),
            steps: Default::default(),
        }
    }

    fn project_changed(&mut self, ctx: &egui::Context, view: &crate::conductor::View) {
        self.epoch = view.epoch();
        self.handle = self.handle.in_epoch(self.epoch);
        self.projects.reset_project();
        self.tempo_drag = None;
        self.meter_drag = None;
        self.swing_drag = None;
        self.tracks = Default::default();
        self.instrument = Default::default();
        self.roll = Default::default();
        self.automation = Default::default();
        self.steps = Default::default();
        widgets::step::cancel_paint(ctx);
        self.scenes = Default::default();
        self.timeline = Default::default();
        self.mixer = Default::default();
        self.mixer_routing = Default::default();
        self.midi_routing = Default::default();
        self.devices = Default::default();
        self.monitor = Default::default();
        self.producer.reset_project(&view.session.project.brief);
        ctx.stop_dragging();
        egui::Popup::close_all(ctx);
        ctx.memory_mut(|mem| {
            if let Some(id) = mem.focused() {
                mem.surrender_focus(id);
            }
        });
    }

    fn transport(
        &mut self,
        ui: &mut egui::Ui,
        view: &crate::conductor::View,
        projects: Option<&crate::projects::Handle>,
    ) {
        let tempo = view.session.project.tempo;
        let playing = view.session.perf.playing;
        let (_, tick) = self.handle.clock();
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("KAPELLMEISTER").strong().color(theme::CHALK));
            if let Some(projects) = projects {
                self.projects
                    .menu(ui, projects, egui::Button::new("Project"))
                    .inner
                    .show(ui);
            }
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
                if let Some(source) = view.tempo_source {
                    let name = match source {
                        crate::conductor::ClockSource::Midi => "MIDI",
                        crate::conductor::ClockSource::Link => "Link",
                    };
                    ui.label(format!("{name} {:.1} BPM", view.effective_bpm));
                    ui.separator();
                    ui.label("Project");
                } else if !view.session.project.tempo_changes.is_empty()
                    && let Some(anchor) =
                        self.handle.shared().clock.anchor().filter(|a| a.rate > 0.0)
                {
                    // The song's own tempo, where it changes on the way.
                    let now = anchor.rate * 60.0 / f64::from(crate::model::PPQ);
                    ui.label(format!("Song {now:.1} BPM"));
                    ui.separator();
                    ui.label("Project");
                }
                let mut bpm = self.tempo_drag.unwrap_or(tempo.bpm);
                let edit = ui.add(
                    egui::DragValue::new(&mut bpm)
                        .range(20.0..=400.0)
                        .speed(0.25)
                        .fixed_decimals(1)
                        .update_while_editing(false)
                        .suffix(" BPM"),
                );
                if edit.changed() {
                    self.tempo_drag = Some(bpm);
                }
                if !edit.dragged()
                    && let Some(bpm) = self.tempo_drag.take()
                {
                    self.handle.user("Set tempo", Command::SetTempo { bpm });
                }
            });
            theme::screen_chip(ui, theme::VOID, |ui| {
                let mut num = self.meter_drag.unwrap_or(tempo.num);
                let edit = ui
                    .add(
                        egui::DragValue::new(&mut num)
                            .range(1..=32)
                            .speed(0.05)
                            .update_while_editing(false),
                    )
                    .on_hover_text("Beats per bar");
                if edit.changed() {
                    self.meter_drag = Some(num);
                }
                if !edit.dragged()
                    && let Some(num) = self.meter_drag.take()
                    && num != tempo.num
                {
                    let den = tempo.den;
                    self.handle
                        .user("Set time signature", Command::SetMeter { num, den });
                }
                ui.label("/");
                let mut den = tempo.den;
                egui::ComboBox::from_id_salt("meter-den")
                    .width(32.0)
                    .selected_text(den.to_string())
                    .show_ui(ui, |ui| {
                        for d in [1u8, 2, 4, 8, 16] {
                            ui.selectable_value(&mut den, d, d.to_string());
                        }
                    })
                    .response
                    .on_hover_text("The note value of one beat");
                if den != tempo.den {
                    let num = tempo.num;
                    self.handle
                        .user("Set time signature", Command::SetMeter { num, den });
                }
            });
            theme::screen_chip(ui, theme::VOID, |ui| {
                let mut swing = self.swing_drag.unwrap_or(f64::from(tempo.swing) * 100.0);
                let edit = ui
                    .add(
                        egui::DragValue::new(&mut swing)
                            .range(0.0..=100.0)
                            .speed(0.5)
                            .fixed_decimals(0)
                            .update_while_editing(false)
                            .suffix("% swing"),
                    )
                    .on_hover_text("At 100 % the off-beat sixteenth sits at 75 % of its pair.");
                if edit.changed() {
                    self.swing_drag = Some(swing);
                }
                if !edit.dragged()
                    && let Some(swing) = self.swing_drag.take()
                {
                    let swing = (swing / 100.0) as f32;
                    if swing != tempo.swing {
                        self.handle.user("Set swing", Command::SetSwing { swing });
                    }
                }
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
                if let Some(audio) = self.engine.audio.info() {
                    let frames = audio
                        .frames
                        .map_or_else(|| "auto".into(), |n| n.to_string());
                    ui.label(format!("{} Hz · {} fr", audio.sample_rate, frames))
                        .on_hover_text(&audio.device.name);
                } else {
                    ui.label("Audio offline");
                }
            });
        });
    }

    fn side(&mut self, ui: &mut egui::Ui, view: &crate::conductor::View) {
        if let Some(t) = self
            .tracks
            .track
            .and_then(|id| view.session.project.track(id))
        {
            self.instrument.show(ui, t, &self.engine, &self.handle);
            ui.separator();
        }
        self.instrument.finish_drag(ui, &self.handle);
        producer::show(ui, &mut self.producer, &self.handle);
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

impl Shell {
    /// Ctrl+Z undoes, Ctrl+Shift+Z redoes.
    fn shortcuts(&self, ctx: &egui::Context) {
        if self.projects.has_dialog() || ctx.text_edit_focused() {
            return;
        }
        let command = egui::Modifiers::COMMAND;
        if ctx.input_mut(|i| i.consume_key(command | egui::Modifiers::SHIFT, egui::Key::Z)) {
            drop(self.handle.redo());
        } else if ctx.input_mut(|i| i.consume_key(command, egui::Key::Z)) {
            drop(self.handle.undo());
        }
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let view = self.handle.view();
        let changed = view.epoch() != self.epoch;
        if changed {
            self.project_changed(root.ctx(), &view);
        }
        discard_previous_input(root, changed, &mut self.previous_input_held);
        let epoch = self.epoch;
        let projects = self.engine.projects.as_ref().map(|p| p.in_epoch(epoch));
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
            .show(root, |ui| {
                ui.push_id(epoch, |ui| self.transport(ui, &view, projects.as_ref()))
            });
        Panel::right("side")
            .frame(pane)
            .resizable(true)
            .default_size(240.0)
            .max_size(root.available_width() * 0.32)
            .show(root, |ui| ui.push_id(epoch, |ui| self.side(ui, &view)));
        self.tracks.poll_created(&self.handle);
        let session = &view.session;
        self.tracks.reconcile(session);
        Panel::bottom("mixer")
            .frame(pane)
            .resizable(true)
            .min_size(150.0)
            .default_size(200.0)
            .show(root, |ui| {
                ui.push_id(epoch, |ui| {
                    if let Some(id) = self.mixer.show(
                        ui,
                        &session.project,
                        self.tracks.track,
                        &self.handle,
                        &self.engine,
                    ) {
                        self.tracks.track = Some(id);
                        self.tracks.reconcile(session);
                    }
                })
            });
        Panel::left("tracks")
            .frame(pane)
            .resizable(true)
            .min_size(168.0)
            .default_size(176.0)
            .max_size(root.available_width() * 0.40)
            .show(root, |ui| {
                ui.push_id(epoch, |ui| self.tracks.show(ui, &view, &self.handle))
            });
        CentralPanel::default()
            .frame(Frame::NONE.fill(theme::VOID).inner_margin(Margin::same(6)))
            .show(root, |ui| {
                ui.push_id(epoch, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.selectable_value(&mut self.editor, Editor::Piano, "Piano roll");
                        ui.selectable_value(&mut self.editor, Editor::Steps, "Steps");
                        ui.selectable_value(&mut self.editor, Editor::Automation, "Automation");
                        ui.selectable_value(&mut self.editor, Editor::Scenes, "Scenes & song");
                        ui.selectable_value(&mut self.editor, Editor::Timeline, "Timeline");
                        ui.selectable_value(&mut self.editor, Editor::Monitor, "MIDI monitor");
                        ui.selectable_value(
                            &mut self.editor,
                            Editor::MixerRouting,
                            "Mixer routing",
                        );
                        ui.selectable_value(&mut self.editor, Editor::MidiRouting, "MIDI routing");
                        ui.selectable_value(&mut self.editor, Editor::Devices, "Devices");
                    });
                    if self.editor == Editor::Devices {
                        ScrollArea::vertical().id_salt("devices").show(ui, |ui| {
                            self.devices.show(ui, &self.handle);
                        });
                        return;
                    }
                    if self.editor == Editor::MidiRouting {
                        ScrollArea::vertical()
                            .id_salt("midi_routing")
                            .show(ui, |ui| {
                                self.midi_routing.show(ui, &session.project, &self.handle);
                            });
                        return;
                    }
                    if self.editor == Editor::MixerRouting {
                        ScrollArea::vertical()
                            .id_salt("mixer_routing")
                            .show(ui, |ui| {
                                self.mixer_routing.show(
                                    ui,
                                    &view,
                                    self.tracks.track,
                                    &self.engine,
                                    &self.handle,
                                );
                            });
                        return;
                    }
                    if self.editor == Editor::Timeline {
                        self.timeline
                            .show(ui, &view, self.tracks.clip, &self.handle, &self.engine);
                        return;
                    }
                    if self.editor == Editor::Monitor {
                        ScrollArea::vertical()
                            .id_salt("midi_monitor")
                            .show(ui, |ui| {
                                self.monitor.show(ui, &session.project, &self.handle);
                            });
                        return;
                    }
                    if self.editor == Editor::Scenes {
                        self.scenes
                            .show(ui, &session.project, &session.perf, &self.handle);
                        return;
                    }
                    if let Some((track, clip)) =
                        self.tracks.clip.and_then(|id| session.project.clip(id))
                    {
                        let (playing, tick) = self.handle.clock();
                        let playhead = view
                            .active_at(track.id, tick.max(0.0) as u64)
                            .filter(|a| playing && a.clip == clip.id && tick >= a.launch as f64)
                            .map(|a| {
                                ((tick as u64 - a.launch) % u64::from(clip.len.max(1))) as u32
                            });
                        if self.editor == Editor::Steps {
                            self.steps.show(ui, track, clip, playhead, &self.handle);
                        } else if self.editor == Editor::Automation {
                            self.automation
                                .show(ui, track, clip, playhead, &self.handle);
                        } else if let Some(cmd) =
                            self.roll.show(ui, clip, session.project.tempo, playhead)
                        {
                            if matches!(cmd, Command::AddNotes { .. }) {
                                // The clip numbers its notes in order: the new one is next_note.
                                let reply = self.handle.submit(Transaction {
                                    author: Author::User,
                                    label: "Edit piano roll".into(),
                                    at: At::Now,
                                    cmds: vec![cmd],
                                });
                                self.roll.select_when_landed(clip.next_note, reply);
                            } else {
                                self.handle.user("Edit piano roll", cmd);
                            }
                        }
                    } else {
                        self.tracks.editor(ui, &session.project);
                    }
                })
            });
        if let Some(projects) = &projects {
            self.projects.guard_close(root.ctx(), projects);
            self.projects.show_dialog(root.ctx(), projects, epoch);
        }
    }
}

/// Input queued while the old song was on screen belongs to that song,
/// including auto-repeat and pointer drags until the controls are released.
fn discard_previous_input(ui: &mut egui::Ui, changed: bool, held: &mut bool) {
    if changed || *held {
        *held = ui.input_mut(|input| {
            input.events.clear();
            !input.keys_down.is_empty() || input.pointer.any_down()
        });
        if *held {
            ui.disable();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_queued_save_and_its_repeats_end_with_the_displayed_song() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let ctx = Context::default();
        let mut held = false;
        let mut frame = |changed, presses: &[bool], saves| {
            let events = presses
                .iter()
                .map(|pressed| Event::Key {
                    key: Key::S,
                    physical_key: None,
                    pressed: *pressed,
                    repeat: false,
                    modifiers: Modifiers::COMMAND,
                })
                .collect();
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    super::discard_previous_input(ui, changed, &mut held);
                    assert_eq!(
                        ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::S)),
                        saves
                    );
                },
            );
            output.textures_delta.clear();
        };
        frame(true, &[true, false], false);
        frame(false, &[true, false], true);
        frame(true, &[true], false);
        frame(false, &[true], false);
        frame(false, &[false], false);
        frame(false, &[true, false], true);
    }
}
