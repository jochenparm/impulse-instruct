//! Information beside the log. Port and controller identities stay scoped
//! to the same project as the frame that displays their names.
use super::*;
use crate::command::{At, Author, Command, Transaction};
use crate::library::Destination;
use egui::{ComboBox, Label};

impl MonitorPanel {
    pub(super) fn port_names(&self, current: &PortNames) -> PortNames {
        let mut names: PortNames = current
            .iter()
            .filter(|((client, _), _)| *client != TRACK_CLIENT)
            .map(|(&id, name)| (id, name.clone()))
            .collect();
        // Keep disconnected endpoints selectable. A live replacement gets
        // its own name in the picker, never on a previous endpoint's row.
        for entry in self.shown.iter().rev() {
            let id = (entry.record.client, entry.record.port);
            names
                .entry(id)
                .or_insert_with(|| current.get(&id).unwrap_or(&entry.name).clone());
        }
        for (name, stat) in &self.stats {
            let id = (stat.client, stat.port);
            names
                .entry(id)
                .or_insert_with(|| current.get(&id).unwrap_or(name).clone());
        }
        names
    }

    pub(super) fn sidebar(&mut self, ui: &mut Ui, view: &View, handle: &Handle) -> bool {
        let names = &self.names;
        let now = handle.shared().monitor.now();
        style::inner_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong("Ports");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    arm(ui, view, handle)
                });
            });
            if names.is_empty() {
                ui.weak("No MIDI ports connected");
            }
            for (&id, port_name) in names {
                let name = port_name.label.as_ref();
                ui.separator();
                ui.horizontal(|ui| {
                    let width = ui.available_width() - tokens::SPACE_XXL * 2.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, tokens::SPACE_XL),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_width(width);
                            let label = ui
                                .add(Label::new(RichText::new(name).strong()).truncate())
                                .on_hover_text(name);
                            probe::identify(&label, &format!("monitor.port.{}.{}", id.0, id.1));
                        },
                    );
                    for (dir, icon) in [(Dir::In, Icon::MidiIn), (Dir::Out, Icon::MidiOut)] {
                        let active = self
                            .shown
                            .iter()
                            .rev()
                            .filter(|entry| entry.name.source == port_name.source)
                            .map(|entry| &entry.record)
                            .find(|r| (r.client, r.port) == id && r.dir == dir)
                            .is_some_and(|r| now.saturating_sub(r.at) < 500_000_000);
                        let ink = if active {
                            tokens::METER_SAFE
                        } else {
                            tokens::TEXT_MUTED
                        };
                        let label = match (dir, active) {
                            (Dir::In, true) => "Receiving",
                            (Dir::Out, true) => "Sending",
                            (Dir::In, false) => "Input idle",
                            (Dir::Out, false) => "Output idle",
                        };
                        let led = ui
                            .label(icon.text().color(ink))
                            .accessible_name(label)
                            .on_hover_text(label);
                        probe::identify(&led, &format!("monitor.port.{}.{}.{dir:?}", id.0, id.1));
                    }
                });
                let activity = self
                    .stats
                    .iter()
                    .filter(|(port, s)| (s.client, s.port) == id && port.source == port_name.source)
                    .map(|(_, s)| {
                        let dir = if s.dir == Dir::In { "in" } else { "out" };
                        match s.clock {
                            Some(c) => format!(
                                "{} {dir} · clock {:.1} BPM · jitter {:.2} ms (worst {:.2})",
                                s.messages, c.bpm, c.jitter_ms, c.worst_ms
                            ),
                            None => format!("{} {dir}", s.messages),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("   ");
                if !activity.is_empty() {
                    ui.small(activity);
                }
            }
        });
        style::inner_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("Held notes");
            let mut any = false;
            for note in handle.shared().monitor.held() {
                if note.epoch != view.epoch() {
                    continue;
                }
                any = true;
                let seconds = note.at.elapsed().as_secs();
                let way = if note.dir == Dir::In { "in" } else { "out" };
                let label = format!(
                    "{} on {}, Ch {} {way}",
                    key_name(note.key),
                    note.name,
                    note.channel + 1
                );
                let id = format!(
                    "monitor.release.{way}.{}.{}.{}.{}",
                    note.addr.client, note.addr.port, note.channel, note.key
                );
                ui.horizontal(|ui| {
                    let release =
                        kit::icon_button(ui, &id, &format!("Release {label}"), Icon::Close, false);
                    if kit::clicked_on(
                        &release,
                        (view.epoch(), note.at, note.addr, note.channel, note.key),
                    ) {
                        self.error = handle.shared().midi(MidiRequest::Release(note)).err();
                    }
                    ui.vertical(|ui| {
                        ui.add(
                            Label::new(RichText::new(&label).color(tokens::METER_HOT)).truncate(),
                        )
                        .on_hover_text(label);
                        ui.small(format!("Held for {seconds} s"));
                    });
                });
            }
            if !any {
                ui.weak("No held notes");
            }
        });
        style::inner_card()
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let learn = ui
                    .horizontal(|ui| {
                        ui.strong("Bound controllers");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let add = kit::icon_action(
                                ui,
                                "monitor.learn",
                                "Learn a controller",
                                Icon::Add,
                            );
                            kit::clicked_on(&add, view.epoch())
                        })
                        .inner
                    })
                    .inner;
                bindings(ui, view, handle);
                learn
            })
            .inner
    }
}

fn arm(ui: &mut Ui, view: &View, handle: &Handle) {
    let project = &view.session.project;
    let perf = &view.session.perf;
    let armed = perf.record;
    let active: Vec<_> = project
        .tracks
        .iter()
        .filter(|t| perf.armed(t.id))
        .map(|t| Destination::new(t))
        .collect();
    let shown = match armed.and_then(|id| project.track(id)) {
        Some(t) => format!("Record: {}", t.name),
        None if active.is_empty() => "Record: off".into(),
        None => format!("Armed: {}", active.len()),
    };
    let arm = ComboBox::from_id_salt("record_arm")
        .width(ui.available_width().min(tokens::MONITOR_PORT))
        .selected_text(shown)
        .show_ui(ui, |ui| {
            let mut choice = None;
            let off = ui.selectable_label(active.is_empty(), "Off");
            probe::identify(&off, "midi.record-arm.off");
            if kit::clicked_on(&off, (view.epoch(), active.clone())) {
                choice = Some(None);
            }
            for t in project.midi_tracks() {
                let row = ui.selectable_label(armed == Some(t.id), &t.name);
                probe::identify(&row, &format!("midi.record-arm.{}", t.id.0));
                if kit::clicked_on(&row, (view.epoch(), Destination::new(t), active.clone())) {
                    choice = Some(Some(t.id));
                }
            }
            if let Some(choice) = choice.filter(|c| *c != armed || !perf.arming.tracks.is_empty()) {
                let target = choice
                    .and_then(|id| project.track(id))
                    .map(|t| Destination::new(t));
                let tx = Transaction {
                    author: Author::User,
                    label: "Arm recording".into(),
                    at: At::Now,
                    cmds: vec![Command::Record { track: choice }],
                };
                let owner = handle.clone();
                handle.submit_checked(view.epoch(), tx, "The recording track changed", move |p| {
                    let live = owner.view();
                    let perf = &live.session.perf;
                    perf.record == armed
                        && p.tracks
                            .iter()
                            .filter(|t| perf.armed(t.id))
                            .map(|t| Destination::new(t))
                            .eq(active.iter().cloned())
                        && target.as_ref().is_none_or(|dest| dest.matches(p))
                });
            }
        });
    probe::identify(&arm.response, "midi.record-arm");
}

fn bindings(ui: &mut Ui, view: &View, handle: &Handle) {
    let project = &view.session.project;
    if project.bindings.is_empty() {
        ui.weak("No controllers learned");
    }
    for b in &project.bindings {
        ui.separator();
        let track = project
            .track(b.track)
            .map_or_else(|| b.track.to_string(), |t| t.name.clone());
        let target = match b.target.insert {
            Some(insert) => format!("{insert} on {track}"),
            None => track,
        };
        let cc = b.when.controllers.as_ref().map_or_else(
            || "Controller".into(),
            |c| {
                if c.lo == c.hi {
                    format!("CC {}", c.lo)
                } else {
                    format!("CC {} to {}", c.lo, c.hi)
                }
            },
        );
        ui.horizontal(|ui| {
            let width = ui.available_width() - tokens::BUTTON_HEIGHT - tokens::SPACE_LG;
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.add(Label::new(format!("{cc} · {}", b.from.label())).truncate());
                ui.small(format!("{target} · parameter {}", b.target.id));
            });
            let remove = kit::icon_action(
                ui,
                &format!("controller.{}.remove", b.id.0),
                "Remove controller",
                Icon::Close,
            );
            if kit::clicked_on(&remove, (view.epoch(), view.cursor_revision, b.clone())) {
                let tx = Transaction {
                    author: Author::User,
                    label: "Remove controller".into(),
                    at: At::Now,
                    cmds: vec![Command::Unbind { binding: b.id }],
                };
                let shown = b.clone();
                let cursor = view.cursor_revision;
                let owner = handle.clone();
                handle.submit_checked(view.epoch(), tx, "The controller changed", move |p| {
                    owner.view().cursor_revision == cursor && p.bindings.contains(&shown)
                });
            }
        });
    }
}
