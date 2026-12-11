//! The band rail: agents, their tracks and the section they are preparing.
mod hiring;
mod history;
mod producer;
mod session;

use egui::{Color32, Frame, RichText, ScrollArea, Ui};

use super::{kit, tokens};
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
                                avatar(ui, name);
                                line(ui, &format!("{prefix}.name"), RichText::new(name).strong());
                                status(ui, &format!("{prefix}.activity"), *activity);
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
                                let mut roles = Vec::new();
                                ui.horizontal_wrapped(|ui| {
                                    for track in project
                                        .tracks
                                        .iter()
                                        .filter(|t| t.owner.as_deref() == Some(name))
                                    {
                                        if track.role != crate::model::Role::Other
                                            && !roles.contains(&track.role)
                                        {
                                            roles.push(track.role);
                                        }
                                        let color = tokens::TRACKS
                                            .get(usize::from(track.color))
                                            .map_or(tokens::TEXT_MUTED, |(_, c)| *c);
                                        Frame::new()
                                            .fill(tokens::CONTROL)
                                            .corner_radius(tokens::RADIUS_PILL)
                                            .inner_margin(egui::Margin::symmetric(
                                                tokens::SPACE_SM as i8,
                                                tokens::SPACE_XS as i8,
                                            ))
                                            .show(ui, |ui| {
                                                let text =
                                                    RichText::new(&track.name).small().color(color);
                                                line(
                                                    ui,
                                                    &format!("{prefix}.track.{}", track.id.0),
                                                    text,
                                                );
                                            });
                                    }
                                });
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
                                if let Some((section, scene)) = sections
                                    .as_ref()
                                    .filter(|_| running)
                                    .and_then(|s| Some((s, project.scene(s.next?)?)))
                                {
                                    let part = if section.owed.iter().any(|owed| owed == name) {
                                        format!("Owes a part for {}", scene.name)
                                    } else {
                                        format!("Part ready for {}", scene.name)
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
                            } else {
                                self.hiring.dismiss(ui, handle, view, name);
                            }
                        });
                    });
                }
                session::show(ui, handle, agent, view, running, heat, sections.as_ref());
            });
    }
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
    Frame::new()
        .fill(tokens::RAISED)
        .stroke(egui::Stroke::new(
            tokens::STROKE_WIDTH,
            if active { tokens::AGENT } else { tokens::LINE },
        ))
        .corner_radius(tokens::RADIUS_MEDIUM)
        .shadow(tokens::CONTROL_SHADOW)
        .inner_margin(tokens::PANEL_INSET as i8)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui);
        });
    ui.add_space(tokens::PANEL_GAP);
}

fn line(ui: &mut Ui, id: &str, text: impl Into<egui::WidgetText>) {
    probe::identify(&ui.label(text), id);
}

fn avatar(ui: &mut Ui, name: &str) {
    let (rect, _) =
        ui.allocate_exact_size(egui::Vec2::splat(tokens::ROW_HEIGHT), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), rect.width() * 0.5, tokens::CONTROL);
    let initial = name.chars().next().unwrap_or_default();
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        egui::FontId::proportional(tokens::BODY),
        tokens::AGENT_TEXT,
    );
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
    Frame::new()
        .fill(tokens::CONTROL)
        .corner_radius(tokens::RADIUS_PILL)
        .inner_margin(egui::Margin::symmetric(
            tokens::SPACE_SM as i8,
            tokens::SPACE_XS as i8,
        ))
        .show(ui, |ui| {
            line(ui, id, RichText::new(word).small().color(ink))
        });
}
