//! The MIDI monitor, for the window to mount: what came in and went out,
//! newest last, filtered by direction and kind; statistics per port (an
//! incoming clock's tempo and jitter, notes left hanging); capture to a
//! file; panic; which track records; and the controllers bound to plugin
//! parameters.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{ComboBox, Grid, RichText, ScrollArea, Ui};

use crate::command::Command;
use crate::conductor::Handle;
use crate::midi::io::MidiRequest;
use crate::midi::monitor::{Dir, Filter, PortStats, Record, TRACK_CLIENT};
use crate::midi::router::RouterStatus;
use crate::model::Project;
use crate::model::routing::{Kind, Msg};
use crate::ui::{midi_panel::MidiPanel, next::tokens, probe};

/// Records the panel keeps on screen.
const SHOWN: usize = 500;
/// How often the statistics are worked out again.
const STATS_EVERY: Duration = Duration::from_millis(500);

/// The kinds the filter offers, and their labels.
const KINDS: [(Kind, &str); 6] = [
    (Kind::Note, "Notes"),
    (Kind::Control, "Controllers"),
    (Kind::PitchBend, "Bends"),
    (Kind::Program, "Programs"),
    (Kind::Clock, "Clock"),
    (Kind::Transport, "Transport"),
];

pub struct MonitorPanel {
    shown: VecDeque<Record>,
    since: u64,
    paused: bool,
    dir: Option<Dir>,
    kinds: [bool; KINDS.len()],
    stats: Vec<PortStats>,
    counted: Option<Instant>,
}

impl Default for MonitorPanel {
    fn default() -> Self {
        MonitorPanel {
            shown: VecDeque::new(),
            since: 0,
            paused: false,
            dir: None,
            kinds: [true; KINDS.len()],
            stats: Vec::new(),
            counted: None,
        }
    }
}

const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

fn key_name(key: u8) -> String {
    format!(
        "{}{}",
        NAMES[usize::from(key % 12)],
        i32::from(key / 12) - 1
    )
}

/// A message as a line of the monitor.
pub(crate) fn describe(msg: &Msg) -> String {
    match *msg {
        Msg::NoteOn {
            channel,
            key,
            velocity,
        } => format!(
            "ch{:<2} note on   {:<4} {velocity}",
            channel + 1,
            key_name(key)
        ),
        Msg::NoteOff { channel, key, .. } => {
            format!("ch{:<2} note off  {}", channel + 1, key_name(key))
        }
        Msg::PolyPressure {
            channel,
            key,
            value,
        } => format!(
            "ch{:<2} pressure  {:<4} {value}",
            channel + 1,
            key_name(key)
        ),
        Msg::Control {
            channel,
            controller,
            value,
        } => format!("ch{:<2} cc {controller:<3}    {value}", channel + 1),
        Msg::Program { channel, program } => format!("ch{:<2} program   {program}", channel + 1),
        Msg::ChannelPressure { channel, value } => {
            format!("ch{:<2} pressure  {value}", channel + 1)
        }
        Msg::PitchBend { channel, value } => format!("ch{:<2} bend      {value}", channel + 1),
        Msg::Clock => "clock".into(),
        Msg::Start => "start".into(),
        Msg::Continue => "continue".into(),
        Msg::Stop => "stop".into(),
        Msg::SongPosition { sixteenths } => format!("position  {sixteenths}/16"),
    }
}

/// The port a record names, as the window shows it.
fn port_name(status: &RouterStatus, project: &Project, client: i32, port: i32) -> String {
    if client == TRACK_CLIENT {
        let track = project.tracks.iter().find(|t| t.id.0 as i32 == port);
        return track.map_or_else(|| format!("track {port}"), |t| t.name.clone());
    }
    if Some(client) == status.client {
        let ours = status.virtual_ports.iter().find(|v| v.port == port);
        return ours.map_or_else(|| format!("ours:{port}"), |v| v.name.clone());
    }
    let found = status
        .ports
        .iter()
        .find(|p| p.client == client && p.port == port);
    found.map_or_else(|| format!("{client}:{port}"), |p| p.name.clone())
}

fn event_row(
    r: &Record,
    status: &RouterStatus,
    project: &Project,
) -> (String, &'static str, String, String) {
    let way = match r.dir {
        Dir::In => "in",
        Dir::Out => "out",
    };
    let mut message = match r.msg {
        crate::midi::monitor::Observed::Midi(msg) => describe(&msg),
        crate::midi::monitor::Observed::SysEx { sysex_bytes } => {
            use std::fmt::Write as _;
            let mut raw = format!("SysEx ({sysex_bytes} bytes)");
            for byte in r.sysex.iter().take(16) {
                let _ = write!(raw, " {byte:02X}");
            }
            if sysex_bytes > 16 && !r.sysex.is_empty() {
                raw.push_str(" …");
            }
            raw
        }
    };
    if let Some(decoded) = &r.decoded {
        message = format!("{decoded}  ·  {message}");
    } else if let Some(name) = &r.parameter {
        message.push_str("  ");
        message.push_str(name);
    }
    (
        format!("{:.3}", r.at as f64 / 1e9),
        way,
        port_name(status, project, r.client, r.port),
        message,
    )
}

impl MonitorPanel {
    fn filter(&self) -> Filter {
        let kinds: Vec<Kind> = KINDS
            .iter()
            .zip(self.kinds)
            .filter(|(_, on)| *on)
            .map(|((kind, _), _)| *kind)
            .collect();
        let mut filter = Filter {
            dir: self.dir,
            ..Filter::default()
        };
        if kinds.len() < KINDS.len() {
            filter.when.kinds = Some(kinds);
        }
        filter
    }

    /// Start over from the newest records the filter keeps.
    fn refilter(&mut self) {
        self.shown.clear();
        self.since = 0;
    }

    pub fn show(&mut self, ui: &mut Ui, project: &Project, handle: &Handle) {
        self.panel(ui, project, handle, MidiPanel::Classic);
    }

    pub(super) fn panel(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        handle: &Handle,
        style: MidiPanel,
    ) {
        let shared = handle.shared();
        let status = shared.routing();
        style.heading(ui, "MIDI monitor");
        self.controls(ui, project, handle, style);
        if !self.paused {
            let new = shared.monitor.since(self.since, &self.filter(), SHOWN);
            if let Some(last) = new.last() {
                self.since = last.seq;
            }
            self.shown.extend(new);
            while self.shown.len() > SHOWN {
                self.shown.pop_front();
            }
        }
        let events = ScrollArea::vertical()
            .id_salt("midi_monitor_log")
            .max_height(240.0)
            .stick_to_bottom(true);
        if matches!(style, MidiPanel::Studio) {
            events.auto_shrink([false, false]).show(ui, |ui| {
                Grid::new("studio_monitor_events")
                    .num_columns(4)
                    .striped(true)
                    .spacing(egui::vec2(tokens::SPACE_LG, tokens::SPACE_XS))
                    .show(ui, |ui| {
                        for (label, id) in [
                            ("Time (s)", "time"),
                            ("Direction", "direction"),
                            ("Port / track", "port"),
                            ("Message", "message"),
                        ] {
                            probe::identify(&ui.strong(label), &format!("monitor.events.{id}"));
                        }
                        ui.end_row();
                        for r in &self.shown {
                            let (time, way, port, message) = event_row(r, &status, project);
                            ui.monospace(&time);
                            ui.label(way);
                            ui.label(&port);
                            let full = format!("{time} {way} {port} {message}");
                            let cell = ui.monospace(&message).accessible_name(full);
                            probe::identify(&cell, &format!("monitor.event.{}", r.seq));
                            ui.end_row();
                        }
                    });
                if self.shown.is_empty() {
                    ui.weak("No matching events");
                }
            });
        } else {
            events.show(ui, |ui| {
                for r in &self.shown {
                    let (time, way, port, message) = event_row(r, &status, project);
                    ui.monospace(format!("{time:>9}  {way:<3}  {port:<26} {message}"));
                }
            });
        }
        if self.counted.is_none_or(|at| at.elapsed() >= STATS_EVERY) {
            self.stats = shared.monitor.stats();
            self.counted = Some(Instant::now());
        }
        self.statistics(ui, &status, project);
        self.bindings(ui, project, handle, style);
    }

    fn controls(&mut self, ui: &mut Ui, project: &Project, handle: &Handle, style: MidiPanel) {
        let shared = handle.shared();
        ui.horizontal_wrapped(|ui| {
            let pause = if self.paused { "Resume" } else { "Pause" };
            if style.button(ui, "monitor.pause", pause).clicked() {
                self.paused = !self.paused;
            }
            if style.button(ui, "monitor.clear", "Clear").clicked() {
                shared.monitor.clear();
                self.refilter();
            }
            let capturing = shared.monitor.capturing();
            let capture = if capturing.is_some() {
                "Stop capture"
            } else {
                "Capture"
            };
            if style.button(ui, "monitor.capture", capture).clicked() {
                let file = capturing.is_none().then(|| {
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    crate::paths::data_dir()
                        .join("captures")
                        .join(format!("midi-{stamp}.jsonl"))
                });
                if let Err(why) = shared.monitor.capture(file) {
                    log::warn!("MIDI capture: {why}");
                }
            }
            if let Some(file) = &capturing {
                probe::identify(
                    &ui.label(
                        RichText::new(file.display().to_string())
                            .small()
                            .color(ui.visuals().weak_text_color()),
                    ),
                    "monitor.capture.path",
                );
            }
            if style.button(ui, "midi.panic", "Panic").clicked()
                && let Err(why) = shared.midi(MidiRequest::Panic)
            {
                log::warn!("MIDI: {why}");
            }
            let armed = handle.view().session.perf.record;
            let name = |id| {
                project
                    .track(id)
                    .map_or("?".to_string(), |t| t.name.clone())
            };
            let shown = armed.map_or_else(
                || "Record: off".to_string(),
                |t| format!("Record: {}", name(t)),
            );
            let arm = ComboBox::from_id_salt("record_arm")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    let mut choice = armed;
                    probe::identify(
                        &ui.selectable_value(&mut choice, None, "Off"),
                        "midi.record-arm.off",
                    );
                    for t in &project.tracks {
                        probe::identify(
                            &ui.selectable_value(&mut choice, Some(t.id), &t.name),
                            &format!("midi.record-arm.{}", t.id.0),
                        );
                    }
                    if choice != armed {
                        handle.user("Arm recording", Command::Record { track: choice });
                    }
                });
            probe::identify(&arm.response, "midi.record-arm");
        });
        ui.horizontal_wrapped(|ui| {
            let mut changed = false;
            for (dir, label, id) in [
                (None, "Both ways", "both"),
                (Some(Dir::In), "In", "in"),
                (Some(Dir::Out), "Out", "out"),
            ] {
                changed |= probe::identified(
                    ui.selectable_value(&mut self.dir, dir, label),
                    &format!("monitor.filter.direction.{id}"),
                )
                .changed();
            }
            ui.add_space(8.0);
            for ((_, label), on) in KINDS.iter().zip(self.kinds.iter_mut()) {
                changed |= probe::identified(
                    ui.checkbox(on, *label),
                    &format!("monitor.filter.kind.{}", label.to_ascii_lowercase()),
                )
                .changed();
            }
            if changed {
                self.refilter();
            }
        });
    }

    fn statistics(&self, ui: &mut Ui, status: &RouterStatus, project: &Project) {
        if self.stats.is_empty() {
            return;
        }
        Grid::new("midi_stats").striped(true).show(ui, |ui| {
            for s in &self.stats {
                let way = match s.dir {
                    Dir::In => "in",
                    Dir::Out => "out",
                };
                ui.label(format!(
                    "{way} {}",
                    port_name(status, project, s.client, s.port)
                ));
                ui.label(format!("{} messages", s.messages));
                match s.clock {
                    Some(c) => ui.label(format!(
                        "clock {:.1} BPM, jitter {:.2} ms (worst {:.2})",
                        c.bpm, c.jitter_ms, c.worst_ms
                    )),
                    None => ui.label(""),
                };
                let hanging: Vec<String> = s
                    .hanging
                    .iter()
                    .map(|h| format!("{} ch{}", key_name(h.key), h.channel + 1))
                    .collect();
                match hanging.is_empty() {
                    true => ui.label(""),
                    false => ui.label(
                        RichText::new(format!("hanging: {}", hanging.join(", ")))
                            .color(ui.visuals().warn_fg_color),
                    ),
                };
                ui.end_row();
            }
        });
    }

    fn bindings(&self, ui: &mut Ui, project: &Project, handle: &Handle, style: MidiPanel) {
        if project.bindings.is_empty() {
            return;
        }
        style.heading(ui, "Controllers");
        for b in &project.bindings {
            ui.horizontal(|ui| {
                let track = project
                    .track(b.track)
                    .map_or_else(|| b.track.to_string(), |t| t.name.clone());
                let of = match b.target.insert {
                    Some(insert) => format!("{insert} on {track}"),
                    None => track,
                };
                ui.label(format!(
                    "{} → parameter {} of {of}",
                    b.from.label(),
                    b.target.id
                ));
                if style
                    .button(ui, &format!("controller.{}.remove", b.id.0), "Remove")
                    .clicked()
                {
                    handle.user("Remove controller", Command::Unbind { binding: b.id });
                }
            });
        }
    }
}
