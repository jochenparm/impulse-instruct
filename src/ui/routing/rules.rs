//! Edit one draft. Applying replaces the complete ordered rule list in one step.
mod actions;

use super::{Cell, Rule, kit, probe, rules_for, rules_text};
use crate::model::routing::{Kind, Match, Range};
use crate::ui::{
    monitor::key_name,
    next::{kit::icon::Icon, tokens},
};
use egui::{Button, Popup, PopupCloseBehavior, Response, Sense, Stroke, Ui, vec2};

pub(super) struct Editor {
    pub target: Cell,
    rules: Vec<Rule>,
    json: Option<String>,
    error: Option<String>,
}

impl Editor {
    pub fn new(target: Cell) -> Self {
        let rules = target.route.as_ref().unwrap().rules.clone();
        Self {
            target,
            rules,
            json: None,
            error: None,
        }
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<Vec<Rule>> {
        let route = self.target.route.as_ref().unwrap();
        let id = format!("route.{}.rules", route.id.0);
        let mut apply = false;
        ui.horizontal_wrapped(|ui| {
            let switch = kit::icon_action(ui, &format!("{id}.menu"), "Rule options", Icon::More);
            Popup::menu(&switch).show(|ui| {
                let mode = if self.json.is_some() {
                    "Edit graphically"
                } else {
                    "Edit as JSON"
                };
                if kit::button(ui, &format!("{id}.mode"), mode).clicked() {
                    if let Some(text) = &self.json {
                        match rules_for(route, text) {
                            Ok(rules) => {
                                self.rules = rules;
                                self.json = None;
                                self.error = None;
                            }
                            Err(why) => self.error = Some(why),
                        }
                    } else {
                        self.json = Some(rules_text(&self.rules));
                    }
                    ui.close();
                }
                if kit::button(ui, &format!("{id}.reset"), "Discard changes").clicked() {
                    self.rules.clone_from(&route.rules);
                    self.json = None;
                    self.error = None;
                    ui.close();
                }
            });
            if self.json.is_none() {
                let add = kit::icon_action(ui, &format!("{id}.add"), "Add rule", Icon::Add);
                if add.clicked() {
                    self.rules.push(Rule {
                        when: Match::default(),
                        then: Vec::new(),
                    });
                }
            }
            let button = kit::button(ui, &format!("{id}.apply"), "Apply rules");
            apply = kit::clicked_on(&button, self.target.clone());
        });
        if let Some(text) = &mut self.json {
            let editor = ui.add(
                egui::TextEdit::multiline(text)
                    .code_editor()
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            probe::identify(
                &editor.accessible_name("Route rules JSON"),
                &format!("{id}.json"),
            );
        } else {
            rows(ui, &id, &mut self.rules);
        }
        if apply {
            let result = match &self.json {
                Some(text) => rules_for(route, text),
                None => {
                    let draft = crate::model::routing::Route {
                        rules: self.rules.clone(),
                        ..route.clone()
                    };
                    draft.check().map(|()| draft.rules)
                }
            };
            match result {
                Ok(rules) => {
                    self.error = None;
                    return Some(rules);
                }
                Err(why) => self.error = Some(why),
            }
        }
        if let Some(why) = &self.error {
            probe::identify(
                &ui.colored_label(ui.visuals().error_fg_color, why),
                &format!("{id}.error"),
            );
        }
        None
    }
}

struct DragRule(usize);

fn rows(ui: &mut Ui, id: &str, rules: &mut Vec<Rule>) {
    if rules.is_empty() {
        ui.weak("All messages pass through unchanged.");
    }
    let mut remove = None;
    let mut reorder = None;
    let len = rules.len();
    for (i, rule) in rules.iter_mut().enumerate() {
        let id = format!("{id}.{i}");
        let row = ui
            .push_id(i, |ui| {
                egui::Frame::new()
                    .fill(tokens::PANEL)
                    .corner_radius(tokens::RADIUS_INNER)
                    .inner_margin(tokens::PANEL_MARGIN)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            let grip = ui
                                .add(egui::Label::new(Icon::Grip.text()).sense(Sense::drag()))
                                .accessible_name(format!("Move rule {}", i + 1))
                                .on_hover_cursor(egui::CursorIcon::Grab)
                                .on_hover_text("Drag to reorder rules");
                            probe::identify(&grip, &format!("{id}.grip"));
                            grip.dnd_set_drag_payload(DragRule(i));
                            ui.weak("When");
                            matches(ui, &id, &mut rule.when);
                            ui.label(Icon::Expand.text());
                            actions::show(ui, &id, &mut rule.then);
                            let more = kit::icon_action(
                                ui,
                                &format!("{id}.more"),
                                "Rule options",
                                Icon::More,
                            );
                            Popup::menu(&more).show(|ui| {
                                for (label, to) in [
                                    ("Move up", i.checked_sub(1)),
                                    ("Move down", (i + 1 < len).then_some(i + 1)),
                                ] {
                                    if let Some(to) = to
                                        && ui.button(label).clicked()
                                    {
                                        reorder = Some((i, to));
                                        ui.close();
                                    }
                                }
                                if kit::button(ui, &format!("{id}.remove"), "Remove rule").clicked()
                                {
                                    remove = Some(i);
                                    ui.close();
                                }
                            });
                        });
                    });
            })
            .response;
        if row.dnd_hover_payload::<DragRule>().is_some() {
            ui.painter().hline(
                row.rect.x_range(),
                row.rect.top(),
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
            );
        }
        if let Some(from) = row.dnd_release_payload::<DragRule>()
            && from.0 < len
        {
            reorder = Some((from.0, i));
        }
    }
    if let Some(i) = remove {
        rules.remove(i);
    } else if let Some((from, to)) = reorder {
        let rule = rules.remove(from);
        rules.insert(to, rule);
    }
}

fn chip(ui: &mut Ui, id: &str, name: &str, action: bool) -> Response {
    let fill = if action {
        tokens::TRACKS[7].1.gamma_multiply(0.55)
    } else {
        tokens::CONTROL
    };
    probe::identified(
        ui.add(
            Button::new(name)
                .fill(fill)
                .corner_radius(tokens::RADIUS_PILL),
        ),
        id,
    )
}

fn edit(response: &Response, draw: impl FnOnce(&mut Ui)) {
    Popup::menu(response)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(tokens::PROJECT_CARD_WIDTH + tokens::SPACE_XXL);
            draw(ui);
        });
}

const KINDS: [(Kind, &str); 9] = [
    (Kind::Note, "Notes"),
    (Kind::Control, "Controllers"),
    (Kind::PitchBend, "Pitch bend"),
    (Kind::Program, "Programs"),
    (Kind::ChannelPressure, "Aftertouch"),
    (Kind::PolyPressure, "Key pressure"),
    (Kind::Clock, "Clock"),
    (Kind::Transport, "Transport"),
    (Kind::SongPosition, "Song position"),
];

fn choose<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    selected: &mut Option<Vec<T>>,
    choices: &[(T, &str)],
) {
    let mut values = selected.clone().unwrap_or_default();
    if kit::button(ui, &format!("{id}.any"), "Any").clicked() {
        *selected = None;
    }
    ui.horizontal_wrapped(|ui| {
        for (i, &(value, name)) in choices.iter().enumerate() {
            let on = values.contains(&value);
            if probe::identified(ui.selectable_label(on, name), &format!("{id}.{i}")).clicked() {
                if on {
                    values.retain(|v| *v != value);
                } else {
                    values.push(value);
                }
                *selected = (!values.is_empty()).then(|| values.clone());
            }
        }
    });
}

fn matches(ui: &mut Ui, id: &str, when: &mut Match) {
    let kinds = when.kinds.as_ref().map(|values| {
        KINDS
            .iter()
            .filter_map(|(k, name)| values.contains(k).then_some(*name))
            .collect::<Vec<_>>()
            .join(", ")
    });
    let kind = chip(
        ui,
        &format!("{id}.kind"),
        kinds.as_deref().unwrap_or("All messages"),
        false,
    );
    edit(&kind, |ui| {
        choose(ui, &format!("{id}.kind"), &mut when.kinds, &KINDS)
    });
    let label = when.channels.as_ref().map(|ch| {
        format!(
            "Ch {}",
            ch.iter()
                .map(|n| (n + 1).to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    });
    let channel = chip(
        ui,
        &format!("{id}.channel"),
        label.as_deref().unwrap_or("All channels"),
        false,
    );
    edit(&channel, |ui| {
        let names = (1..=16).map(|n| n.to_string()).collect::<Vec<_>>();
        let choices = names
            .iter()
            .enumerate()
            .map(|(i, s)| (i as u8, s.as_str()))
            .collect::<Vec<_>>();
        choose(ui, &format!("{id}.channel"), &mut when.channels, &choices);
    });
    let mut add = None;
    let mut absent = Vec::new();
    for (name, value) in [
        ("Key", &mut when.keys),
        ("Velocity", &mut when.velocities),
        ("Controller", &mut when.controllers),
    ] {
        let Some(range) = value.as_mut() else {
            absent.push(name);
            continue;
        };
        let number = |n: u8| {
            if name == "Key" {
                key_name(n)
            } else {
                n.to_string()
            }
        };
        let label = if range.lo == range.hi {
            format!("{name} {}", number(range.lo))
        } else {
            format!("{name} {}–{}", number(range.lo), number(range.hi))
        };
        let key = format!("{id}.match.{name}");
        let button = chip(ui, &key, &label, false);
        let mut remove = false;
        edit(&button, |ui| {
            ui.strong(name);
            range_control(ui, &key, &mut range.lo, &mut range.hi);
            remove = ui.button("Remove condition").clicked();
        });
        if remove {
            *value = None;
        }
    }
    if !absent.is_empty() {
        let button = kit::icon_action(ui, &format!("{id}.when"), "Add condition", Icon::Add);
        Popup::menu(&button).show(|ui| {
            for name in absent {
                if kit::button(ui, &format!("{id}.when.{name}"), name).clicked() {
                    add = Some(name);
                    ui.close();
                }
            }
        });
    }
    if let Some(name) = add {
        let value = match name {
            "Key" => &mut when.keys,
            "Velocity" => &mut when.velocities,
            _ => &mut when.controllers,
        };
        *value = Some(Range { lo: 0, hi: 127 });
    }
}

fn range_control(ui: &mut Ui, id: &str, lo: &mut u8, hi: &mut u8) {
    ui.horizontal(|ui| {
        probe::identify(
            &ui.add(egui::DragValue::new(lo).range(0..=*hi))
                .accessible_name("Minimum"),
            &format!("{id}.min"),
        );
        let (rect, r) = ui.allocate_exact_size(
            vec2(tokens::MONITOR_TIME, tokens::SPACE_XL),
            Sense::click_and_drag(),
        );
        let rail = rect.shrink(tokens::SPACE_SM);
        let x = |n: u8| egui::lerp(rail.x_range(), f32::from(n) / 127.);
        if let Some(p) = r.interact_pointer_pos() {
            let value = (127. * ((p.x - rail.left()) / rail.width()).clamp(0., 1.)).round() as u8;
            let thumb = r.id.with("upper");
            let upper = ui.data_mut(|d| {
                *d.get_temp_mut_or_insert_with(thumb, || p.x >= (x(*lo) + x(*hi)) * 0.5)
            });
            if upper {
                *hi = value.max(*lo);
            } else {
                *lo = value.min(*hi);
            }
        }
        if !r.is_pointer_button_down_on() {
            ui.data_mut(|d| d.remove::<bool>(r.id.with("upper")));
        }
        ui.painter().hline(
            rail.x_range(),
            rail.center().y,
            Stroke::new(tokens::SPACE_XS, tokens::GROUND),
        );
        ui.painter().hline(
            x(*lo)..=x(*hi),
            rail.center().y,
            Stroke::new(tokens::SPACE_XS, tokens::TEXT_MUTED),
        );
        for n in [*lo, *hi] {
            ui.painter().circle_filled(
                egui::pos2(x(n), rail.center().y),
                tokens::SPACE_SM,
                tokens::TEXT,
            );
        }
        probe::identify(
            &ui.add(egui::DragValue::new(hi).range(*lo..=127))
                .accessible_name("Maximum"),
            &format!("{id}.max"),
        );
    });
}
