//! The band rail: agents, their tracks and the section they are preparing.
mod hiring;
pub(super) mod history;
mod producer;
pub(super) mod session;

use egui::{Color32, Frame, RichText, ScrollArea, Sense, Ui, pos2};

use super::{kit, style, tokens};
use crate::{
    agent::{self, Activity, PRODUCER, Status, Who, jam},
    conductor,
    ui::probe,
};

#[derive(Default)]
pub(super) struct Band {
    pub(super) hovering: bool,
    hiring: hiring::Hiring,
    producer: producer::Settings,
}

impl Band {
    pub(super) fn player_menu(
        &mut self,
        ui: &mut Ui,
        handle: &conductor::Handle,
        view: &conductor::View,
    ) {
        use egui::containers::menu::{MenuConfig, SubMenuButton};
        let config =
            MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (button, _) = SubMenuButton::new("Player").config(config).ui(ui, |ui| {
            self.hiring.poll();
            self.hiring.open = false;
            ui.set_width(tokens::BAND_WIDTH);
            ScrollArea::vertical()
                .max_height(tokens::DETAIL_HEIGHT)
                .show(ui, |ui| {
                    self.hiring.form(ui, handle, view);
                    if !self.hiring.error.is_empty() {
                        ui.colored_label(tokens::METER_CLIP, &self.hiring.error);
                    }
                });
        });
        probe::identify(&button, "create.player");
    }

    pub(super) fn folded(ui: &mut Ui, agent: &agent::Handle, view: &conductor::View) -> bool {
        let players = jam::band(&view.session.project);
        let mut open = false;
        ScrollArea::vertical()
            .id_salt("band.avatars")
            .show(ui, |ui| {
                ui.spacing_mut().button_padding = egui::Vec2::ZERO;
                for name in std::iter::once(PRODUCER).chain(players.iter().map(String::as_str)) {
                    let activity = agent.status(|s| s.activity(name));
                    let (label, color) = activity_label(activity);
                    let title = format!("{name} · {label}");
                    let r = ui
                        .add_sized(
                            egui::Vec2::splat(tokens::BUTTON_HEIGHT),
                            egui::Button::new(name.chars().next().unwrap_or('?').to_string())
                                .corner_radius(tokens::RADIUS_PILL),
                        )
                        .accessible_name(&title)
                        .on_hover_text(&title);
                    let dot = r.rect.right_bottom() - egui::Vec2::splat(tokens::SPACE_XS);
                    ui.painter()
                        .circle_filled(dot, tokens::RADIUS_MARKER as f32, color);
                    probe::identify(&r, &format!("band.folded.{name}"));
                    open |= r.clicked();
                }
            });
        open
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        handle: &conductor::Handle,
        agent: &agent::Handle,
        view: &conductor::View,
    ) {
        self.rail(ui, handle, agent, view, None);
    }

    pub(super) fn on_stage(
        &mut self,
        ui: &mut Ui,
        handle: &conductor::Handle,
        agent: &agent::Handle,
        view: &conductor::View,
        pinned: &mut bool,
    ) {
        self.rail(ui, handle, agent, view, Some(pinned));
    }

    fn rail(
        &mut self,
        ui: &mut Ui,
        handle: &conductor::Handle,
        agent: &agent::Handle,
        view: &conductor::View,
        stage: Option<&mut bool>,
    ) {
        self.hiring.poll();
        let project = &view.session.project;
        let players = jam::band(project);
        // Release the status lock before drawing or calling any agent controls.
        let (members, jam) = agent.status(|s| {
            let members: Vec<_> = std::iter::once(PRODUCER)
                .chain(players.iter().map(String::as_str))
                .map(|name| {
                    (
                        name,
                        s.activity(name),
                        !s.draft(name, view, project).is_empty(),
                        last_line(s, name).map(str::to_owned),
                    )
                })
                .collect();
            let jam = session::JamCard::from(s);
            (members, jam)
        });
        if stage.is_none() {
            egui::Panel::bottom("band.session")
                .frame(Frame::NONE)
                .show_separator_line(false)
                .show(ui, |ui| {
                    session::show(ui, handle, agent, view, &jam);
                });
        }
        ScrollArea::vertical()
            .id_salt("band.rail")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Band").size(tokens::HEADING).strong());
                    if !jam.running
                        && let Some(pinned) = stage
                        && kit::icon_action(
                            ui,
                            "stage.band.fold",
                            "Fold band",
                            kit::icon::Icon::BandPanel,
                        )
                        .clicked()
                    {
                        *pinned = false;
                    }
                    let count = members.len();
                    ui.weak(if count == 1 {
                        "1 agent".into()
                    } else {
                        format!("{count} agents")
                    });
                    wrap_action(ui, "Hire player");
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
                for (name, activity, writing, last) in &members {
                    let name = *name;
                    let prefix = format!("band.agent.{name}");
                    ui.push_id(&prefix, |ui| {
                        card(ui, *activity != Activity::Idle, |ui| {
                            let compact = compact_cards(ui);
                            egui::containers::Sides::new().shrink_left().show(
                                ui,
                                |ui| {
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
                                    let title = ui
                                        .add(
                                            egui::Label::new(RichText::new(name).strong())
                                                .truncate(),
                                        )
                                        .on_hover_text(name)
                                        .accessible_name(name);
                                    probe::identify(&title, &format!("{prefix}.name"));
                                },
                                |ui| {
                                    // The right side lays out towards the left. Keep the
                                    // controls visible even for a long name or activity.
                                    if name != PRODUCER {
                                        self.hiring.dismiss(ui, handle, view, name, compact);
                                    }
                                    status(ui, &format!("{prefix}.activity"), *activity);
                                },
                            );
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
                                if let Some(scene) = jam
                                    .sections
                                    .as_ref()
                                    .filter(|_| jam.running)
                                    .and_then(|s| project.scene(s.next?))
                                {
                                    use session::Delivery;
                                    let prepared = jam::composed(project, scene.id, name);
                                    let part = match jam.delivery(name, *writing, prepared) {
                                        Delivery::Draft => format!("Draft for {}", scene.name),
                                        Delivery::Owed => format!("Owes a part for {}", scene.name),
                                        Delivery::Ready => format!("Part ready for {}", scene.name),
                                        Delivery::NoPart => format!("No part in {}", scene.name),
                                    };
                                    line(
                                        ui,
                                        &format!("{prefix}.part"),
                                        RichText::new(part).small().color(tokens::AGENT_TEXT),
                                    );
                                }
                            }
                            if let Some(text) = last {
                                Frame::new()
                                    .fill(tokens::PANEL)
                                    .corner_radius(tokens::RADIUS_INNER)
                                    .inner_margin(tokens::SPACE_SM as i8)
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        line(ui, &format!("{prefix}.line"), text);
                                    });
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
            let padding = egui::vec2(tokens::SPACE_SM, tokens::HAIRLINE);
            let text = egui::WidgetText::from(RichText::new(&track.name).small()).into_galley(
                ui,
                Some(egui::TextWrapMode::Truncate),
                (ui.max_rect().width() - 2.0 * padding.x).max(0.0),
                egui::TextStyle::Small,
            );
            // Allocate the whole chip in the wrapping row. A short name can
            // start on the next line instead of shrinking into the last gap.
            let (rect, response) =
                ui.allocate_exact_size(text.size() + 2.0 * padding, Sense::hover());
            ui.painter().rect_filled(rect, tokens::RADIUS_PILL, color);
            ui.painter()
                .galley(rect.min + padding, text, tokens::GROUND);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Label, response.enabled(), &track.name)
            });
            let response = response.on_hover_text(&track.name);
            probe::identify(&response, &format!("{prefix}.track.{}", track.id.0));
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

// Measured inside the card, after the panel, card and scrollbar take their space.
fn compact_cards(ui: &Ui) -> bool {
    ui.available_width() < *tokens::BAND_LIMITS.start()
}

/// Move a whole button to the next row before the kit lays out its label.
fn wrap_action(ui: &mut Ui, label: &str) {
    let text = egui::WidgetText::from(label).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let width = text.size().x + 2.0 * ui.spacing().button_padding.x;
    if ui.available_size_before_wrap().x < width {
        ui.end_row();
    }
}

fn line(ui: &mut Ui, id: &str, text: impl Into<egui::WidgetText>) {
    probe::identify(&ui.label(text), id);
}

fn activity_label(activity: Activity) -> (&'static str, Color32) {
    match activity {
        Activity::Idle => ("Idle", tokens::TEXT_MUTED),
        Activity::Answering => ("Answering", tokens::AGENT_TEXT),
        Activity::Planning => ("Planning", tokens::AGENT_TEXT),
        Activity::Composing => ("Composing", tokens::AGENT_TEXT),
        Activity::Touching => ("Adjusting", tokens::AGENT_TEXT),
        Activity::Listening => ("Listening", tokens::AGENT_TEXT),
    }
}

fn status(ui: &mut Ui, id: &str, activity: Activity) {
    let (word, ink) = activity_label(activity);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::Session, ui::next::screen_tests::Screen};
    use egui::{Panel, vec2};

    #[test]
    fn held_controls_leave_a_restarted_jam_and_its_identical_section_alone() {
        use crate::{
            agent::{Input, jam::Adjustment},
            ui::next::screen_tests::{press, release},
        };
        let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let view = handle.view();
        let (agent, sent) = agent::Handle::detached();
        agent.show(|s| {
            s.jam = true;
            s.jam_generation = 1;
            s.sections = Some(jam::Sections {
                current: Some(crate::model::SceneId(1)),
                start_bar: 4,
                switch_bar: 12,
                can_adjust: true,
                ..jam::Sections::default()
            });
        });
        let mut band = Band::default();
        let screen = Screen::new(vec2(400.0, 700.0));
        let mut draw = |events| screen.frame(events, |ui| band.show(ui, &handle, &agent, &view));
        draw(vec![]);
        for (id, adjustment) in [
            ("band.jam", None),
            ("band.jam.extend", Some(Adjustment::Extend)),
            ("band.jam.hold", Some(Adjustment::Hold(true))),
        ] {
            let at = draw(vec![])[id].rect.center();
            draw(press(at));
            // Stop and Start both land between frames. The replacement shows the same section.
            agent.show(|s| s.jam_generation += 2);
            draw(release(at));
            assert!(
                sent.try_recv().is_err(),
                "{id} acted on the replacement jam"
            );

            for combined in [false, true] {
                // Both inputs can be waiting when the next frame first sees the new jam.
                let mut events = press(at);
                agent.show(|s| s.jam_generation += 2);
                if combined {
                    events.extend(release(at));
                }
                draw(events);
                if !combined {
                    draw(release(at));
                }
                assert!(sent.try_recv().is_err(), "{id} accepted a queued press");
            }

            // The release belongs to the old jam even when a fresh press on
            // the same button is delivered in that frame. Its own release works.
            draw(press(at));
            agent.show(|s| s.jam_generation += 2);
            draw(vec![]);
            let mut events = release(at);
            events.extend(press(at));
            draw(events);
            assert!(sent.try_recv().is_err(), "{id} reused the fresh press");
            draw(release(at));
            let (epoch, generation) = match (sent.try_recv().expect(id), adjustment) {
                (Input::Jam(false, Some(stamp)), None) => stamp,
                (
                    Input::Section {
                        epoch,
                        generation,
                        start: 4,
                        action,
                    },
                    Some(expected),
                ) if action == expected => (epoch, generation),
                _ => panic!("{id} sent the wrong command"),
            };
            assert_eq!(epoch, view.epoch());
            assert_eq!(generation, agent.status(|s| s.jam_generation));
        }
    }

    #[test]
    fn a_long_owes_list_leaves_extend_and_hold_on_screen_at_800_by_500() {
        let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let view = handle.view();
        let (agent, _sent) = agent::Handle::detached();
        agent.show(|s| {
            s.jam = true;
            s.sections = Some(jam::Sections {
                can_adjust: true,
                switch_bar: 8,
                owed: (1..=40).map(|n| format!("Percussionist {n}")).collect(),
                ..jam::Sections::default()
            });
        });
        let mut band = Band::default();
        let screen = Screen::new(vec2(800.0, 500.0));
        // The window's header, then the band rail at its widest for 800 points.
        let mut draw = || {
            screen.frame(vec![], |root| {
                Panel::top("header")
                    .exact_size(tokens::TOP_HEIGHT + 2.0 * tokens::SPACE_XS)
                    .show(root, |_| {});
                Panel::right("band")
                    .default_size(tokens::BAND_WIDTH)
                    .size_range(*tokens::BAND_LIMITS.start()..=800.0 / 3.0)
                    .frame(style::panel())
                    .show(root, |ui| band.show(ui, &handle, &agent, &view));
            })
        };
        // The Jam card's panel takes its measured height from the frame before.
        draw();
        let shown = draw();
        for id in ["band.jam.extend", "band.jam.hold", "band.jam.owed"] {
            let rect = shown[id].rect;
            assert!(rect.bottom() <= 500.0, "{id} ends at {}", rect.bottom());
        }
    }
}
