//! Information beside the log. Port and controller identities stay scoped
//! to the same project as the frame that displays their names.
use super::*;
use crate::command::{At, Author, Command, Transaction};
use egui::{ComboBox, Label};

impl MonitorPanel {
    pub(super) fn port_names(&self, status: &RouterStatus, project: &Project) -> Ports {
        let mut names = Ports::new();
        for p in &status.ports {
            let label = p.name.clone();
            names.insert((p.client, p.port), label);
        }
        if let Some(client) = status.client {
            for p in &status.virtual_ports {
                names.insert((client, p.port), p.name.clone());
            }
        }
        for (c, p) in self
            .shown
            .iter()
            .map(|r| (r.client, r.port))
            .chain(self.stats.iter().map(|s| (s.client, s.port)))
        {
            names
                .entry((c, p))
                .or_insert_with(|| port_name(status, project, c, p));
        }
        names
    }

    pub(super) fn sidebar(&self, ui: &mut Ui, view: &View, handle: &Handle, names: &Ports) -> bool {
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
            for (&id, name) in names {
                ui.separator();
                ui.horizontal(|ui| {
                    let width = ui.available_width() - tokens::SPACE_XXL * 2.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, tokens::SPACE_XL),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_width(width);
                            ui.add(Label::new(RichText::new(name).strong()).truncate())
                                .on_hover_text(name);
                        },
                    );
                    for (dir, icon) in [(Dir::In, Icon::MidiIn), (Dir::Out, Icon::MidiOut)] {
                        let active = self
                            .shown
                            .iter()
                            .rev()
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
                    .filter(|s| (s.client, s.port) == id)
                    .map(|s| {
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
            for s in &self.stats {
                for note in &s.hanging {
                    any = true;
                    let name = &names[&(s.client, s.port)];
                    let seconds = now.saturating_sub(note.since) / 1_000_000_000;
                    let way = if s.dir == Dir::In { "in" } else { "out" };
                    ui.label(
                        RichText::new(format!(
                            "{} on {name}, Ch {} {way}",
                            key_name(note.key),
                            note.channel + 1
                        ))
                        .color(tokens::METER_HOT),
                    );
                    ui.small(format!("Held for {seconds} s, no note off yet"));
                }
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
    let armed = view.session.perf.record;
    let shown = armed.and_then(|id| project.track(id)).map_or_else(
        || "Record: off".to_owned(),
        |t| format!("Record: {}", t.name),
    );
    let arm = ComboBox::from_id_salt("record_arm")
        .width(ui.available_width().min(tokens::MONITOR_PORT))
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
                let allocation = choice
                    .and_then(|id| project.track(id))
                    .map(|t| t.allocation.clone());
                let tx = Transaction {
                    author: Author::User,
                    label: "Arm recording".into(),
                    at: At::Now,
                    cmds: vec![Command::Record { track: choice }],
                };
                handle.submit_checked(view.epoch(), tx, "The recording track changed", move |p| {
                    allocation.as_ref().is_none_or(|a| {
                        p.track_by_allocation(a)
                            .is_some_and(|t| Some(t.id) == choice)
                    })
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
