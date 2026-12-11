//! The band rail: agents, their tracks and the section they are preparing.
mod hiring;
mod history;
mod producer;
mod session;

use egui::{Color32, Frame, RichText, ScrollArea, Sense, Ui, pos2};

use super::{kit, style, tokens};
use crate::{
    agent::{self, Activity, PRODUCER, Status, Who, jam},
    conductor,
    ui::probe,
};

#[derive(Default)]
pub(super) struct Band {
    hiring: hiring::Hiring,
    producer: producer::Settings,
}

impl Band {
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        handle: &conductor::Handle,
        agent: &agent::Handle,
        view: &conductor::View,
    ) {
        self.hiring.poll();
        let project = &view.session.project;
        let players = jam::band(project);
        // Release the status lock before drawing or calling any agent controls.
        let (members, running, heat, sections) = agent.status(|s| {
            let members: Vec<_> = std::iter::once(PRODUCER)
                .chain(players.iter().map(String::as_str))
                .map(|name| {
                    (
                        name,
                        s.activity(name),
                        last_line(s, name).map(str::to_owned),
                    )
                })
                .collect();
            (members, s.jam, s.heat, s.sections.clone())
        });
        egui::Panel::bottom("band.session")
            .frame(Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                session::show(ui, handle, agent, view, running, heat, sections.as_ref());
            });
        ScrollArea::vertical()
            .id_salt("band.rail")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Band").size(tokens::HEADING).strong());
                    let count = members.len();
                    ui.weak(if count == 1 {
                        "1 agent".into()
                    } else {
                        format!("{count} agents")
                    });
                    if kit::pill(ui, "band.hire", "Hire player", self.hiring.open).clicked() {
                        self.hiring.open = !self.hiring.open;
                    }
                });
                if self.hiring.open {
                    card(ui, false, |ui| self.hiring.form(ui, handle, view));
                }
                if !self.hiring.error.is_empty() {
                    line(ui, "band.hire.error", &self.hiring.error);
                }
                for (name, activity, last) in &members {
                    let name = *name;
                    let prefix = format!("band.agent.{name}");
                    ui.push_id(&prefix, |ui| {
                        card(ui, *activity != Activity::Idle, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                kit::avatar(
                                    ui,
                                    &format!("{prefix}.avatar"),
                                    name,
                                    if *activity == Activity::Idle {
                                        tokens::LINE_STRONG
                                    } else {
                                        tokens::AGENT
                                    },
                                );
                                line(ui, &format!("{prefix}.name"), RichText::new(name).strong());
                                status(ui, &format!("{prefix}.activity"), *activity);
                                if name != PRODUCER {
                                    self.hiring.dismiss(ui, handle, view, name);
                                }
                            });
                            if name == PRODUCER {
                                line(
                                    ui,
                                    &format!("{prefix}.role"),
                                    RichText::new("Leads the band")
                                        .small()
                                        .color(tokens::TEXT_MUTED),
                                );
                            } else {
                                tracks(ui, project, name, &prefix);
                                if let Some((section, scene)) = sections
                                    .as_ref()
                                    .filter(|_| running)
                                    .and_then(|s| Some((s, project.scene(s.next?)?)))
                                {
                                    let part = if section.owed.iter().any(|owed| owed == name) {
                                        format!("Owes a part for {}", scene.name)
                                    } else if jam::composed(project, scene.id, name) {
                                        format!("Part ready for {}", scene.name)
                                    } else {
                                        format!("No part in {}", scene.name)
                                    };
                                    line(
                                        ui,
                                        &format!("{prefix}.part"),
                                        RichText::new(part).small().color(tokens::AGENT_TEXT),
                                    );
                                }
                            }
                            if let Some(text) = last {
                                line(ui, &format!("{prefix}.line"), RichText::new(text).italics());
                            }
                            history::show(ui, handle, view, name);
                            if name == PRODUCER {
                                producer::show(ui, handle, agent, view, &mut self.producer);
                            }
                        });
                    });
                }
            });
    }
}

fn tracks(ui: &mut Ui, project: &crate::model::Project, name: &str, prefix: &str) {
    let mut roles = Vec::new();
    ui.horizontal_wrapped(|ui| {
        for track in project
            .tracks
            .iter()
            .filter(|t| t.owner.as_deref() == Some(name))
        {
            if track.role != crate::model::Role::Other && !roles.contains(&track.role) {
                roles.push(track.role);
            }
            let color = tokens::TRACKS
                .get(usize::from(track.color))
                .map_or(tokens::TEXT_MUTED, |(_, c)| *c);
            Frame::new()
                .fill(color)
                .corner_radius(tokens::RADIUS_PILL)
                .inner_margin(egui::Margin::symmetric(
                    tokens::SPACE_SM as i8,
                    tokens::HAIRLINE as i8,
                ))
                .show(ui, |ui| {
                    let text = RichText::new(&track.name).small().color(tokens::GROUND);
                    line(ui, &format!("{prefix}.track.{}", track.id.0), text);
                });
        }
        let role = if roles.is_empty() {
            "Player".into()
        } else {
            roles
                .iter()
                .map(|role| format!("{role:?}"))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        line(
            ui,
            &format!("{prefix}.role"),
            RichText::new(role).small().color(tokens::TEXT_MUTED),
        );
    });
}

fn last_line<'a>(status: &'a Status, name: &str) -> Option<&'a str> {
    status.lines.iter().rev().find_map(|line| {
        match line.who {
            Who::Producer if name == PRODUCER => Some(line.text.as_str()),
            Who::Player if name != PRODUCER => line.text.strip_prefix(name)?.strip_prefix(": "),
            _ => None,
        }
        .filter(|text| !text.trim().is_empty())
    })
}

fn card(ui: &mut Ui, active: bool, content: impl FnOnce(&mut Ui)) {
    let mut frame = style::inner_card();
    if active {
        frame = frame.stroke(egui::Stroke::new(tokens::HAIRLINE, tokens::AGENT));
    }
    frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        content(ui);
    });
    ui.add_space(tokens::PANEL_GAP);
}

fn line(ui: &mut Ui, id: &str, text: impl Into<egui::WidgetText>) {
    probe::identify(&ui.label(text), id);
}

fn status(ui: &mut Ui, id: &str, activity: Activity) {
    let (word, ink): (&str, Color32) = match activity {
        Activity::Idle => ("Idle", tokens::TEXT_MUTED),
        Activity::Answering => ("Answering", tokens::AGENT_TEXT),
        Activity::Planning => ("Planning", tokens::AGENT_TEXT),
        Activity::Composing => ("Composing", tokens::AGENT_TEXT),
        Activity::Touching => ("Adjusting", tokens::AGENT_TEXT),
        Activity::Listening => ("Listening", tokens::AGENT_TEXT),
    };
    kit::status_pill(ui, id, word, ink);
}

pub(super) fn segments(ui: &mut Ui, current: u32, length: u32) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), tokens::SPACE_SM),
        Sense::hover(),
    );
    // On a very long section each segment represents several bars.
    let count = length.min((rect.width() / tokens::SPACE_SM).max(1.0) as u32);
    let stride = rect.width() / count as f32;
    let active = u64::from(current - 1) * u64::from(count) / u64::from(length);
    for index in 0..count {
        let start = rect.left() + index as f32 * stride;
        let color = match u64::from(index).cmp(&active) {
            std::cmp::Ordering::Less => tokens::AGENT,
            std::cmp::Ordering::Equal => tokens::TEXT,
            std::cmp::Ordering::Greater => tokens::CONTROL,
        };
        let segment = egui::Rect::from_min_max(
            pos2(start, rect.top()),
            pos2(start + (stride - tokens::HAIRLINE).max(0.0), rect.bottom()),
        );
        ui.painter()
            .rect_filled(segment, tokens::RADIUS_MARKER, color);
    }
}
