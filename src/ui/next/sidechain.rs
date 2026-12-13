//! Post-fader sources for the insert on a device card or mixer strip.
use super::{devices::Gesture, kit, tokens as t};
use crate::{
    command::Command,
    conductor::{Handle, View},
    engine::supervisor::KeyInfo,
    model::{Insert, InsertId, Project, Sidechain, StripRef, mixer::InsertInstance},
    ui::probe,
};
use egui::{Button, Direction, ScrollArea, Ui};
use std::sync::Arc;

#[derive(Clone)]
struct Source(Arc<()>);

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

fn source(project: &Project, route: Option<Sidechain>) -> Option<Source> {
    Some(Source(match route?.source {
        StripRef::Track { track } => project.track(track)?.allocation.clone(),
        StripRef::Bus { bus } => project.bus(bus)?.allocation.clone(),
        StripRef::Master => return None,
    }))
}

// Undo can replace either end of the connection without changing its ID or name.
#[derive(Clone, PartialEq)]
struct Edit {
    insert: InsertId,
    instance: InsertInstance,
    before: Option<Sidechain>,
    after: Option<Sidechain>,
    from: Option<Source>,
    to: Option<Source>,
}

impl Edit {
    fn new(project: &Project, effect: &Insert, after: Option<Sidechain>) -> Self {
        Self {
            insert: effect.id,
            instance: effect.instance(),
            before: effect.sidechain,
            after,
            from: source(project, effect.sidechain),
            to: source(project, after),
        }
    }

    fn submit(self, handle: &Handle, epoch: u64) {
        let tx = Gesture {
            label: "Route sidechain".into(),
            cmds: vec![Command::SetSidechain {
                insert: self.insert,
                sidechain: self.after,
            }],
        };
        drop(handle.submit_checked(
            epoch,
            tx.transaction(),
            "The effect or its sidechain changed",
            move |project| {
                project
                    .insert(self.insert)
                    .is_some_and(|(_, _, i)| self == Self::new(project, i, self.after))
            },
        ));
    }
}

pub(super) fn summary(
    ui: &mut Ui,
    project: &Project,
    route: Sidechain,
    key: &KeyInfo,
) -> egui::Response {
    let source = match route.source {
        StripRef::Track { track } => project.track(track).map(|t| t.name.as_str()),
        StripRef::Bus { bus } => project.bus(bus).map(|b| b.name.as_str()),
        StripRef::Master => None,
    }
    .unwrap_or("Missing source");
    ui.horizontal(|ui| {
        let delay = if route.enabled {
            format!("{} frames", key.delay)
        } else {
            "Off".to_owned()
        };
        ui.label(egui::RichText::new(delay).size(t::CAPTION))
            .on_hover_text("Sidechain compensation");
        kit::meter_with_length(
            ui,
            &format!("insert.{}.key", key.insert.0),
            "Sidechain level",
            Direction::LeftToRight,
            key.level[0].max(key.level[1]),
            t::METER_LENGTH / 2.,
        );
        ui.add(egui::Label::new(egui::RichText::new(source).size(t::CAPTION)).truncate())
            .on_hover_text(source);
    })
    .response
}

pub(in crate::ui) fn button(
    ui: &mut Ui,
    handle: &Handle,
    view: &View,
    effect: &Insert,
    key: Option<&KeyInfo>,
) -> egui::Response {
    let button = Button::new(egui::RichText::new("Sidechain").size(t::CAPTION))
        .selected(effect.sidechain.is_some_and(|s| s.enabled))
        .stroke(egui::Stroke::NONE);
    match key {
        Some(key) => {
            egui::containers::menu::MenuButton::from_button(button)
                .ui(ui, |ui| chooser(ui, handle, view, effect, key))
                .0
        }
        None => ui
            .add_enabled(false, button)
            .on_disabled_hover_text("This effect has no sidechain input"),
    }
}

fn chooser(ui: &mut Ui, handle: &Handle, view: &View, effect: &Insert, key: &KeyInfo) {
    let project = &view.session.project;
    let base = format!("insert.{}.sidechain", effect.id.0);
    let route = effect.sidechain;
    let sources = project.key_sources(effect.id);
    let current = Edit::new(project, effect, None);
    let clicked = |response: &egui::Response, after, to| {
        let edit = Edit {
            after,
            to,
            ..current.clone()
        };
        if kit::clicked_on(response, (view.epoch(), edit.clone())) && after != route {
            edit.submit(handle, view.epoch());
        }
    };
    ui.set_width(t::DEVICE_CARD_WIDTH);
    ui.spacing_mut().interact_size.y = t::SPACE_XL;
    ui.horizontal(|ui| {
        ui.strong("Sidechain");
        let mut on = route.is_some_and(|k| k.enabled);
        let toggle = ui
            .add_enabled_ui(
                route.is_some_and(|k| k.enabled || sources.contains(&k.source)),
                |ui| kit::toggle(ui, &format!("{base}.enable"), "Enable sidechain", &mut on),
            )
            .inner;
        clicked(
            &toggle,
            route.map(|k| Sidechain {
                enabled: !k.enabled,
                ..k
            }),
            current.from.clone(),
        );
        ui.label(if key.channels == 1 { "Mono" } else { "Stereo" });
    });
    ui.horizontal(|ui| {
        ui.label("Key");
        kit::meter(
            ui,
            &format!("{base}.meter"),
            "Key level",
            Direction::LeftToRight,
            key.level[0].max(key.level[1]),
        );
        ui.label(format!("{} frames", key.delay))
            .on_hover_text("Delay applied to the sidechain to align it with this effect’s input");
    });
    ui.separator();
    ui.label("Source after fader");
    ScrollArea::vertical()
        .max_height(ui.ctx().content_rect().height() / 2.)
        .show(ui, |ui| {
            let option =
                |ui: &mut Ui, id: &str, name: &str, choice: Option<(StripRef, &Arc<()>)>| {
                    let strip = choice.map(|(strip, _)| strip);
                    let allowed = strip.is_none_or(|s| sources.contains(&s));
                    let selected = route.map(|k| k.source) == strip;
                    let response = ui
                        .add_enabled(allowed, Button::selectable(selected, name).truncate())
                        .on_disabled_hover_text(
                            "This connection would feed the signal back into itself",
                        );
                    probe::identify(&response, &format!("{base}.{id}"));
                    clicked(
                        &response,
                        strip.map(|source| Sidechain {
                            source,
                            enabled: true,
                        }),
                        choice.map(|(_, allocation)| Source(allocation.clone())),
                    );
                };
            option(ui, "none", "None", None);
            for (group, title) in [(false, "Tracks"), (true, "Groups")] {
                let mut rows = project
                    .tracks
                    .iter()
                    .filter(|track| track.is_group() == group)
                    .peekable();
                if rows.peek().is_some() {
                    ui.weak(title);
                }
                for track in rows {
                    option(
                        ui,
                        &format!("track.{}", track.id.0),
                        &track.name,
                        Some((StripRef::Track { track: track.id }, &track.allocation)),
                    );
                }
            }
            if !project.buses.is_empty() {
                ui.weak("Returns");
            }
            for bus in &project.buses {
                option(
                    ui,
                    &format!("bus.{}", bus.id.0),
                    &bus.name,
                    Some((StripRef::Bus { bus: bus.id }, &bus.allocation)),
                );
            }
        });
}

#[test]
fn a_short_press_cannot_transfer_to_a_new_source_with_the_same_id_and_name() {
    use crate::{
        command::Session,
        conductor,
        model::TrackId,
        ui::next::screen_tests::{Screen, press, release},
    };
    use std::time::Duration;

    let (h, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let add = |name: &str| Command::AddTrack {
        name: name.into(),
        role: None,
    };
    let submit = |cmds| {
        h.submit(
            Gesture {
                label: "Setup".into(),
                cmds,
            }
            .transaction(),
        )
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
    };
    submit(vec![
        add("Bass"),
        Command::AddInsert {
            strip: StripRef::Track { track: TrackId(0) },
            plugin: "clap:delay".into(),
            at: None,
        },
    ]);
    submit(vec![add("Kick")]);

    let screen = Screen::new(egui::vec2(880., 600.));
    let draw = |events| {
        let view = h.view();
        let insert = &view.session.project.tracks[0].inserts[0];
        let key = KeyInfo {
            insert: insert.id,
            instance: insert.instance(),
            channels: 2,
            level: [0.; 2],
            delay: 0,
        };
        screen.frame(events, |ui| {
            let response = button(ui, &h, &view, insert, Some(&key));
            probe::identify(&response, "picker");
        })
    };
    let row = "insert.1.sidechain.track.2";
    for replace in [true, false] {
        draw(vec![]);
        let menu = draw(vec![])["picker"].rect.center();
        draw(press(menu));
        draw(release(menu));
        draw(vec![]);
        let point = draw(vec![])[row].rect.center();
        draw(press(point));
        if replace {
            assert!(h.undo().recv_timeout(wait).unwrap().is_some());
            submit(vec![add("Kick")]);
        }
        let before = h.view().session.project.rev;
        assert_eq!(draw(vec![])[row].rect.center(), point);
        draw(release(point));
        assert!(!draw(vec![]).contains_key(row));
        // Flush the window command without changing history.
        assert!(
            h.undo_when_at(Some(u64::MAX))
                .recv_timeout(wait)
                .unwrap()
                .is_none()
        );
        let view = h.view();
        let route = view.session.project.tracks[0].inserts[0].sidechain;
        assert_eq!(route.is_some(), !replace);
        assert_eq!(view.session.project.rev, before + u64::from(!replace));
    }
}
