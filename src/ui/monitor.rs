//! MIDI monitor. Capture stores the individual messages. Pausing, filtering
//! and folding runs change only the window's view of them.
mod filters;
mod log;
mod ports;
mod rows;

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use egui::{RichText, ScrollArea, Ui};

use crate::conductor::{Handle, View};
use crate::midi::io::MidiRequest;
use crate::midi::monitor::{Dir, Filter, Observed, PortStats, Record, TRACK_CLIENT};
use crate::midi::router::RouterStatus;
use crate::model::Project;
use crate::model::routing::Msg;
use crate::ui::{
    next::{kit, kit::icon::Icon, style, tokens},
    probe,
};

type Port = (i32, i32);
type Ports = BTreeMap<Port, String>;

const SHOWN: usize = 500;
const STATS_EVERY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct MonitorPanel {
    // The same ALSA address can be reused while a row is still on screen.
    // Keep each displayed name with its message, even after resuming.
    shown: VecDeque<(Record, String)>,
    names: Ports,
    since: u64,
    paused: bool,
    filters: filters::Filters,
    stats: Vec<PortStats>,
    counted: Option<Instant>,
    error: Option<String>,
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

fn event_row(r: &Record) -> (String, &'static str, String) {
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
    (format!("{:.3}", r.at as f64 / 1e9), way, message)
}

impl MonitorPanel {
    /// The Studio header lays out the action buttons from right to left.
    pub(super) fn actions(&mut self, ui: &mut Ui, handle: &Handle, epoch: u64) {
        let shared = handle.shared();
        let panic = kit::icon_action(ui, "midi.panic", "Panic", Icon::Panic);
        if kit::clicked_on(&panic, epoch) {
            self.error = shared.midi(MidiRequest::Panic).err();
        }
        let clear = kit::icon_action(ui, "monitor.clear", "Clear", Icon::Clear);
        if kit::clicked_on(&clear, epoch) {
            shared.monitor.clear();
            self.shown.clear();
            self.stats.clear();
            self.counted = None;
        }
        let capturing = shared.monitor.capturing();
        let label = if capturing.is_some() {
            "Stop capture"
        } else {
            "Capture"
        };
        let capture = kit::icon_button(
            ui,
            "monitor.capture",
            label,
            Icon::Capture,
            capturing.is_some(),
        )
        .on_hover_text("Capture to a file (JSON lines)");
        if kit::clicked_on(&capture, (epoch, capturing.clone())) {
            let file = capturing.is_none().then(|| {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis());
                crate::paths::data_dir()
                    .join("captures")
                    .join(format!("midi-{stamp}.jsonl"))
            });
            self.error = shared.monitor.capture(file).err();
        }
        let label = if self.paused { "Resume" } else { "Pause" };
        let pause = kit::icon_button(
            ui,
            "monitor.pause",
            label,
            if self.paused { Icon::Play } else { Icon::Pause },
            self.paused,
        );
        if kit::clicked_on(&pause, (epoch, self.paused)) {
            self.paused = !self.paused;
        }
    }

    fn refresh(&mut self, handle: &Handle, project: &Project) {
        if self.paused {
            return;
        }
        let monitor = &handle.shared().monitor;
        let new = monitor.since(self.since, &Filter::default(), SHOWN);
        if self.counted.is_none_or(|at| at.elapsed() >= STATS_EVERY) {
            self.stats = monitor.stats();
            self.counted = Some(Instant::now());
        }
        self.names = self.port_names(&handle.shared().routing(), project, &new);
        if let Some(last) = new.last() {
            self.since = last.seq;
            self.shown.extend(new.into_iter().map(|record| {
                let name = self.names[&(record.client, record.port)].clone();
                (record, name)
            }));
            self.shown.drain(..self.shown.len().saturating_sub(SHOWN));
        }
    }

    /// Returns true when the user asks to learn a controller on Devices.
    pub(super) fn show(&mut self, ui: &mut Ui, view: &View, handle: &Handle) -> bool {
        self.refresh(handle, &view.session.project);
        let width = ui.available_width();
        let wide = width >= tokens::MONITOR_LOG_MIN + tokens::MONITOR_SIDEBAR + tokens::SPACE_MD;
        let mut learn = false;
        ui.spacing_mut().item_spacing.y = tokens::SPACE_SM;
        if let Some(why) = &self.error {
            ui.colored_label(tokens::METER_HOT, why);
        }
        if let Some(path) = handle.shared().monitor.capturing() {
            let label = path.display().to_string();
            let shown = ui.add(egui::Label::new(RichText::new(&label).small()).truncate());
            probe::identify(&shown, "monitor.capture.path");
            shown.on_hover_text(label);
        }
        let log = |panel: &mut Self, ui: &mut Ui| {
            panel.filters.show(ui, &panel.names);
            panel.log(ui);
        };
        if wide {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SPACE_MD;
                let layout = egui::Layout::top_down(egui::Align::Min);
                let size = egui::vec2(
                    width - tokens::MONITOR_SIDEBAR - tokens::SPACE_MD,
                    ui.available_height(),
                );
                ui.allocate_ui_with_layout(size, layout, |ui| {
                    ui.set_width(size.x);
                    log(self, ui);
                });
                ui.allocate_ui_with_layout(ui.available_size(), layout, |ui| {
                    ScrollArea::vertical()
                        .id_salt("monitor.sidebar")
                        .show(ui, |ui| {
                            learn = self.sidebar(ui, view, handle);
                        });
                });
            });
        } else {
            let info =
                egui::CollapsingHeader::new("Ports, held notes and controllers").show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("monitor.details")
                        .max_height(ui.available_height() * 0.5)
                        .show(ui, |ui| {
                            learn = self.sidebar(ui, view, handle);
                        });
                });
            probe::identify(&info.header_response, "monitor.details");
            log(self, ui);
        }
        learn
    }
}
