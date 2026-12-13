//! The filters work on the retained rows, including when paused.
use std::collections::BTreeSet;

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Notes,
    Controllers,
    Bends,
    Programs,
    SysEx,
    Clock,
    Pressure,
    Transport,
}

impl Group {
    fn of(msg: Observed) -> Self {
        let Observed::Midi(msg) = msg else {
            return Self::SysEx;
        };
        use crate::model::routing::Kind;
        match msg.kind() {
            Kind::Note => Self::Notes,
            Kind::Control => Self::Controllers,
            Kind::PitchBend => Self::Bends,
            Kind::Program => Self::Programs,
            Kind::Clock => Self::Clock,
            Kind::Transport | Kind::SongPosition => Self::Transport,
            Kind::PolyPressure | Kind::ChannelPressure => Self::Pressure,
        }
    }
}

#[derive(Default)]
pub(super) struct Filters {
    directions: BTreeSet<Dir>,
    groups: BTreeSet<Group>,
    ports: BTreeSet<Port>,
}

fn chip<T: Ord>(
    ui: &mut Ui,
    excluded: &mut BTreeSet<T>,
    key: T,
    id: &str,
    name: &str,
    icon: Option<Icon>,
) {
    let on = !excluded.contains(&key);
    if kit::filter_chip(ui, id, name, on, icon).clicked() {
        if on {
            excluded.insert(key);
        } else {
            excluded.remove(&key);
        }
    }
}

impl Filters {
    pub(super) fn keeps(&self, r: &Record) -> bool {
        !self.directions.contains(&r.dir)
            && !self.groups.contains(&Group::of(r.msg))
            && !self.ports.contains(&(r.client, r.port))
    }

    pub(super) fn show(&mut self, ui: &mut Ui, ports: &PortNames) {
        self.ports.retain(|p| ports.contains_key(p));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = tokens::SPACE_XS;
            chip(
                ui,
                &mut self.directions,
                Dir::In,
                "monitor.filter.direction.in",
                "In",
                Some(Icon::MidiIn),
            );
            chip(
                ui,
                &mut self.directions,
                Dir::Out,
                "monitor.filter.direction.out",
                "Out",
                Some(Icon::MidiOut),
            );
            ui.add_space(tokens::SPACE_XS);
            for (group, id, name) in [
                (Group::Notes, "notes", "Notes"),
                (Group::Controllers, "controllers", "Controllers"),
                (Group::Bends, "bends", "Pitch bend"),
                (Group::Programs, "programs", "Programs"),
                (Group::SysEx, "sysex", "SysEx"),
                (Group::Clock, "clock", "Clock"),
            ] {
                chip(
                    ui,
                    &mut self.groups,
                    group,
                    &format!("monitor.filter.kind.{id}"),
                    name,
                    None,
                );
            }
            ui.add_space(tokens::SPACE_XS);
            let mut shown = 0;
            for (&(client, port), name) in ports {
                if shown == 4
                    || ui.available_size_before_wrap().x
                        < tokens::MONITOR_PORT + tokens::BUTTON_HEIGHT
                {
                    break;
                }
                let text = match name.label.split_once(':') {
                    Some((client, port)) if port.starts_with(client) => port,
                    _ => name.label.as_ref(),
                };
                let short = if text.chars().count() > 17 {
                    format!(
                        "{}…{}",
                        text.chars().take(8).collect::<String>(),
                        text.chars()
                            .skip(text.chars().count() - 8)
                            .collect::<String>()
                    )
                } else {
                    text.to_owned()
                };
                let id = format!("monitor.filter.port.{client}.{port}");
                chip(
                    ui,
                    &mut self.ports,
                    (client, port),
                    &id,
                    &short,
                    Some(Icon::Devices),
                );
                shown += 1;
            }
            let more = kit::more_filters(ui);
            egui::Popup::menu(&more)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    chip(
                        ui,
                        &mut self.groups,
                        Group::Pressure,
                        "monitor.filter.kind.pressure",
                        "Pressure",
                        None,
                    );
                    chip(
                        ui,
                        &mut self.groups,
                        Group::Transport,
                        "monitor.filter.kind.transport",
                        "Transport",
                        None,
                    );
                    ScrollArea::vertical()
                        .id_salt("monitor.more.ports")
                        .max_height(ui.ctx().content_rect().height() * 0.5)
                        .show(ui, |ui| {
                            for (&(client, port), name) in ports.iter().skip(shown) {
                                let id = format!("monitor.filter.port.{client}.{port}");
                                chip(ui, &mut self.ports, (client, port), &id, &name.label, None);
                            }
                        });
                    if kit::button(ui, "monitor.filter.reset", "Show all").clicked() {
                        *self = Self::default();
                        ui.close();
                    }
                });
        });
    }
}
