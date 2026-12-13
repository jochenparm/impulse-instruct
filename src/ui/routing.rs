//! Click a crossing to connect or disconnect two endpoints. The rule editor
//! keeps a private draft until Apply, scoped to the displayed route.
mod matrix;
mod rules;

use std::sync::Arc;

use crossbeam_channel::Receiver;
use egui::{Grid, RichText, ScrollArea, TextEdit, Ui};

use crate::command::{At, Author, Command, Refusal, Transaction};
use crate::conductor::{Done, Handle, View};
use crate::midi::router::{self, RouteState, RouterStatus};
use crate::midi::seq::Addr;
use crate::midi::studio;
use crate::model::Project;
use crate::model::routing::{Endpoint, Route, RouteId, Rule};
use crate::ui::{
    next::{kit, kit::icon::Icon, style, tokens},
    probe,
};
use rules::Editor;

/// What a row or column stands for.
#[derive(Clone, PartialEq)]
enum Spot {
    Port(Addr),
    Virtual(String),
    Track(crate::model::TrackId),
    /// A port a route names that is not there now.
    Missing(String),
}

/// One row or column of the matrix.
struct Line {
    spot: Spot,
    /// What a new route from or to it names.
    end: Endpoint,
    label: String,
}

/// Studio route IDs are positions in a list. A replacement can have the
/// same index and contents, so keep the published list alive while held.
#[derive(Clone)]
struct StudioVersion(Arc<studio::Studio>);

impl PartialEq for StudioVersion {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, PartialEq)]
struct Cell {
    epoch: u64,
    cursor: u64,
    studio: Option<StudioVersion>,
    from: Endpoint,
    to: Endpoint,
    row: Spot,
    column: Spot,
    route: Option<Route>,
}

impl Cell {
    fn matches(
        &self,
        view: &View,
        status: &RouterStatus,
        project: &Project,
        routes: &[Route],
    ) -> bool {
        // Undo can reuse a project route ID. Other edits on this history
        // branch leave the gesture valid if the cell itself is unchanged.
        if view.epoch() != self.epoch || view.cursor_revision != self.cursor {
            return false;
        }
        let here = |from: &Endpoint, to: &Endpoint| {
            spot(status, project, from, true) == self.row
                && spot(status, project, to, false) == self.column
        };
        here(&self.from, &self.to)
            && match &self.route {
                Some(route) => routes.iter().find(|r| r.id == route.id) == Some(route),
                None => !routes.iter().any(|r| here(&r.from, &r.to)),
            }
    }

    fn current_studio(&self, handle: &Handle, now: &Arc<studio::Studio>) -> bool {
        let view = handle.view();
        self.studio
            .as_ref()
            .is_some_and(|version| Arc::ptr_eq(&version.0, now))
            && self.matches(
                &view,
                &handle.shared().routing(),
                &view.session.project,
                &now.routes,
            )
    }

    fn set(
        self,
        handle: &Handle,
        rules: Option<Vec<Rule>>,
        enabled: Option<bool>,
    ) -> Result<(), String> {
        let id = self.route.as_ref().unwrap().id;
        if self.studio.is_some() {
            studio::edit_if(
                handle.shared(),
                |now| self.current_studio(handle, now),
                |next| {
                    let route = &mut next.routes[id.0 as usize];
                    if let Some(rules) = rules {
                        route.rules = rules;
                    }
                    if let Some(enabled) = enabled {
                        route.enabled = enabled;
                    }
                },
            )?;
        } else {
            self.send(
                handle,
                "Change MIDI route",
                Command::SetRoute {
                    route: id,
                    rules,
                    enabled,
                },
            );
        }
        Ok(())
    }

    fn toggle(self, handle: &Handle) -> Result<(), String> {
        if self.studio.is_some() {
            studio::edit_if(
                handle.shared(),
                |now| self.current_studio(handle, now),
                |next| match &self.route {
                    Some(route) => next.routes.retain(|r| r.id != route.id),
                    None => next.routes.push(Route {
                        id: RouteId::default(),
                        from: self.from.clone(),
                        to: self.to.clone(),
                        rules: Vec::new(),
                        enabled: true,
                    }),
                },
            )?;
            return Ok(());
        }
        self.submit(handle);
        Ok(())
    }

    fn submit(self, handle: &Handle) -> Receiver<Result<Done, Refusal>> {
        let (label, cmd) = match &self.route {
            Some(route) => (
                "Remove MIDI route",
                Command::RemoveRoute { route: route.id },
            ),
            None => (
                "Add MIDI route",
                Command::AddRoute {
                    from: self.from.clone(),
                    to: self.to.clone(),
                    rules: None,
                },
            ),
        };
        self.send(handle, label, cmd)
    }

    fn send(self, handle: &Handle, label: &str, cmd: Command) -> Receiver<Result<Done, Refusal>> {
        let tx = Transaction {
            author: Author::User,
            label: label.into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        let owner = handle.clone();
        handle.submit_checked(self.epoch, tx, "The MIDI route changed", move |project| {
            self.matches(
                &owner.view(),
                &owner.shared().routing(),
                project,
                &project.routes,
            )
        })
    }
}

/// The line a route's end lands on: the port it resolves to (whichever
/// way it is named), our virtual port, or the missing name.
fn spot(status: &RouterStatus, project: &Project, end: &Endpoint, sending: bool) -> Spot {
    match end {
        Endpoint::Virtual { name } => Spot::Virtual(name.clone()),
        Endpoint::Track { track }
            if !sending && project.track(*track).is_some_and(|t| t.is_midi()) =>
        {
            Spot::Track(*track)
        }
        Endpoint::Track { .. } => Spot::Missing(end.label()),
        Endpoint::Port { name } => {
            let usable = status
                .ports
                .iter()
                .filter(|p| if sending { p.input } else { p.output });
            match router::find(usable, name) {
                Some(addr) => Spot::Port(addr),
                None => Spot::Missing(name.clone()),
            }
        }
    }
}

#[derive(Default)]
pub struct Routing {
    /// All shows both scopes and adds project routes by default.
    scope: Option<bool>,
    /// Virtual ports named here but not routed yet.
    new_ports: Vec<String>,
    new_port: String,
    editing: Option<Editor>,
    /// Why the last rules edit was refused.
    error: Option<String>,
}

fn port_lines(status: &RouterStatus, sending: bool) -> Vec<Line> {
    let usable = status
        .ports
        .iter()
        .filter(|p| if sending { p.input } else { p.output });
    let lines = usable.map(|p| {
        // Check both axes. Equal endpoint names would also hide the
        // connection between a separate input and output as a self-route.
        let (mut label, name) = super::midi_panel::port_choice(status.ports.iter(), p);
        if p.network {
            label.push_str(" (network)");
        }
        Line {
            spot: Spot::Port(p.addr()),
            end: Endpoint::Port { name },
            label,
        }
    });
    lines.collect()
}

/// Rules as JSON to edit, without the tests they leave out.
pub(crate) fn rules_text(rules: &[Rule]) -> String {
    fn prune(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.retain(|_, v| !v.is_null());
                map.values_mut().for_each(prune);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(prune),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(rules).unwrap_or_default();
    prune(&mut value);
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

/// Parse and validate a draft before sending it to the project or studio.
fn rules_for(route: &Route, text: &str) -> Result<Vec<Rule>, String> {
    let candidate = Route {
        rules: serde_json::from_str(text).map_err(|why| why.to_string())?,
        ..route.clone()
    };
    candidate.check()?;
    Ok(candidate.rules)
}

impl Routing {
    pub(super) fn show(&mut self, ui: &mut Ui, view: &View, handle: &Handle) {
        let shared = handle.shared();
        let status = shared.routing();
        let studio = shared.studio();
        ui.horizontal_wrapped(|ui| {
            for (scope, id, label, tip) in [
                (None, "all", "All", "Show both. New routes belong to the project."),
                (Some(false), "project", "Project", "Saved with this project."),
                (Some(true), "studio", "Studio", "Run before project routes and outlive projects. A track destination follows its ID in the open project."),
            ] {
                if kit::filter_chip(ui, &format!("studio.routing.scope.{id}"), label, self.scope == scope, None).on_hover_text(tip).clicked() {
                    self.scope = scope;
                }
            }
            ui.add_space(tokens::SPACE_MD);
            let name = TextEdit::singleline(&mut self.new_port)
                .hint_text("Virtual port")
                .desired_width(tokens::MONITOR_TIME);
            let field = ui.add(name).accessible_name("Virtual port");
            probe::identify(&field, "studio.virtual-port.name");
            let add = kit::icon_action(ui, "studio.virtual-port.add", "Add virtual port", Icon::Add);
            if (add.clicked() || field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) && !self.new_port.trim().is_empty() {
                self.new_ports.push(self.new_port.trim().to_string());
                self.new_port.clear();
            }
            if status.client.is_none() {
                ui.weak("No ALSA sequencer. Routes wait for a connection.");
            }
        });
        let matrix = matrix::Matrix::new(view, &status, &studio, self.scope, &self.new_ports);
        if self
            .editing
            .as_ref()
            .is_some_and(|editor| !matrix.cells.contains(&editor.target))
        {
            self.editing = None;
        }
        matrix.show(ui, self, handle);
        ui.add_space(tokens::SPACE_SM);
        for target in &matrix.cells {
            let route = target.route.as_ref().unwrap();
            let in_studio = target.studio.is_some();
            let state = status.routes.iter().find(|s| {
                s.studio == in_studio
                    && s.id == route.id
                    && s.from == route.from
                    && s.to == route.to
            });
            let label = |lines: &[Line], spot: &Spot| {
                lines
                    .iter()
                    .find(|l| l.spot == *spot)
                    .unwrap()
                    .label
                    .clone()
            };
            let names = format!(
                "{} → {}",
                label(&matrix.rows, &target.row),
                label(&matrix.columns, &target.column)
            );
            ui.push_id(("route", in_studio, route.id), |ui| {
                self.route_row(ui, &names, state, target, handle);
            });
        }
        if let Some(why) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, why);
        }
    }

    fn route_row(
        &mut self,
        ui: &mut Ui,
        names: &str,
        state: Option<&RouteState>,
        target: &Cell,
        handle: &Handle,
    ) {
        let route = target.route.as_ref().unwrap();
        let studio = target.studio.is_some();
        let prefix = if studio && self.scope.is_none() {
            "studio.route"
        } else {
            "route"
        };
        let id = format!("{prefix}.{}", route.id.0);
        let how = match state {
            Some(s) if s.live => "running".to_string(),
            Some(s) if !s.enabled => "off".to_string(),
            Some(s) => {
                let names: Vec<String> = s.missing.iter().map(Endpoint::label).collect();
                format!("waiting for {}", names.join(" and "))
            }
            None => "starting".to_string(),
        };
        ui.horizontal_wrapped(|ui| {
            kit::activity_light(ui, &format!("{id}.activity"), state.is_some_and(|s| s.live));
            ui.strong(names);
            ui.weak(if studio { "Studio" } else { "Project" });
            probe::identify(
                &ui.label(
                    RichText::new(how)
                        .small()
                        .color(ui.visuals().weak_text_color()),
                ),
                &format!("{id}.status"),
            );

            let switch = kit::icon_button(
                ui,
                &format!("{id}.enabled"),
                if route.enabled { "Off" } else { "On" },
                Icon::Power,
                route.enabled,
            )
            .on_hover_text(if route.enabled {
                "Disable route"
            } else {
                "Enable route"
            });
            if kit::clicked_on(&switch, target.clone()) {
                self.error = target.clone().set(handle, None, Some(!route.enabled)).err();
            }
            let open = self
                .editing
                .as_ref()
                .is_some_and(|editor| &editor.target == target);
            let rules = kit::filter_chip(
                ui,
                &format!("{id}.rules"),
                &format!("Rules ({})", route.rules.len()),
                open,
                Some(Icon::Effect),
            );
            if kit::clicked_on(&rules, target.clone()) {
                self.error = None;
                self.editing = (!open).then(|| Editor::new(target.clone()));
            }
            let remove = kit::icon_action(ui, &format!("{id}.remove"), "Remove route", Icon::Clear);
            if kit::clicked_on(&remove, target.clone()) {
                self.error = target.clone().toggle(handle).err();
            }
        });
        let Some(editor) = self.editing.as_mut().filter(|e| &e.target == target) else {
            return;
        };
        let revision = match &target.studio {
            Some(studio) => router::Revision::Studio(Arc::downgrade(&studio.0)),
            None => router::Revision::Project(target.cursor),
        };
        let stats = handle
            .shared()
            .monitor
            .traffic(target.epoch, revision, route.id);
        let mut apply = None;
        style::inner_card().show(ui, |ui| {
            let wide = ui.available_width() >= tokens::MONITOR_LOG_MIN + tokens::PROJECT_CARD_WIDTH;
            if wide {
                ui.horizontal_top(|ui| {
                    let width =
                        ui.available_width() - tokens::PROJECT_CARD_WIDTH - tokens::PANEL_GAP;
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        apply = editor.show(ui);
                    });
                    ui.vertical(|ui| {
                        ui.set_width(tokens::PROJECT_CARD_WIDTH);
                        traffic(ui, route.id, stats);
                    });
                });
            } else {
                apply = editor.show(ui);
                traffic(ui, route.id, stats);
            }
        });
        if let Some(rules) = apply {
            self.error = target.clone().set(handle, Some(rules), None).err();
        }
    }
}

fn traffic(ui: &mut Ui, id: RouteId, counts: crate::midi::monitor::Counts) {
    ui.vertical(|ui| {
        ui.strong("Last 10 seconds");
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), tokens::SPACE_XXL * 2.),
            egui::Sense::hover(),
        );
        ui.painter()
            .rect_filled(rect, tokens::RADIUS_INNER, tokens::GROUND);
        let plot = rect.shrink(tokens::SPACE_SM);
        let peak = counts
            .bars
            .iter()
            .map(|(pass, lost)| pass + lost)
            .max()
            .unwrap_or_default()
            .max(1);
        let scale = plot.height() / peak as f32;
        for (index, &(pass, lost)) in counts.bars.iter().enumerate() {
            let x = plot.left() + plot.width() * (index as f32 + 0.5) / counts.bars.len() as f32;
            let split = plot.bottom() - lost as f32 * scale;
            if pass > 0 {
                ui.painter().vline(
                    x,
                    (split - pass as f32 * scale)..=split,
                    egui::Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT_MUTED),
                );
            }
            if lost > 0 {
                ui.painter().vline(
                    x,
                    split..=plot.bottom(),
                    egui::Stroke::new(tokens::STROKE_WIDTH, tokens::METER_CLIP),
                );
            }
        }
        let mut count = |label: &str, n: usize| {
            probe::identify(
                &ui.label(format!("{label} · {n}")),
                &format!("route.{}.stats.{label}", id.0),
            );
        };
        count("Notes passed", counts.notes);
        count("Controllers passed", counts.controllers);
        for (rule, n) in counts.drops {
            count(&format!("Dropped by rule {rule}"), n);
        }
        for (label, n) in [
            ("Other messages", counts.other),
            ("Suppressed", counts.suppressed),
            ("Not sent", counts.not_sent),
        ] {
            if n > 0 {
                count(label, n);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::Session, conductor};

    #[test]
    fn a_fresh_cell_addresses_its_own_port_even_when_names_repeat() {
        let port = |client, name: &str, input, output| router::PortInfo {
            name: name.into(),
            client,
            port: 1,
            input,
            output,
            network: false,
        };
        let status = RouterStatus {
            ports: vec![
                port(20, "Keys", true, true),
                port(21, "KEYS", true, true),
                port(22, "Drums", true, false),
                port(23, "Drums", false, true),
                port(24, "Organ", true, true),
            ],
            ..Default::default()
        };
        let project = Session::default().project;
        for sending in [true, false] {
            let lines = port_lines(&status, sending);
            assert_ne!(lines[0].end, lines[1].end);
            for line in &lines {
                assert!(spot(&status, &project, &line.end, sending) == line.spot);
            }
            assert!(lines[1].label.contains("21:1"));
            // A unique name remains portable.
            assert_eq!(
                lines[3].end,
                Endpoint::Port {
                    name: "Organ".into()
                }
            );
        }
        // Two separate ports must not be hidden as a route to itself.
        let rows = port_lines(&status, true);
        let columns = port_lines(&status, false);
        assert_ne!(rows[2].end, columns[2].end);
    }

    fn cell(handle: &Handle, studio: bool) -> Cell {
        let view = handle.view();
        let studio = studio.then(|| StudioVersion(handle.shared().studio()));
        let routes = match &studio {
            Some(s) => &s.0.routes,
            None => &view.session.project.routes,
        };
        Cell {
            epoch: view.epoch(),
            cursor: view.cursor_revision,
            from: Endpoint::Virtual {
                name: "Keys".into(),
            },
            to: Endpoint::Virtual {
                name: "Organ".into(),
            },
            row: Spot::Virtual("Keys".into()),
            column: Spot::Virtual("Organ".into()),
            route: routes.first().cloned(),
            studio,
        }
    }

    #[test]
    fn the_conductor_rechecks_the_route_shown_on_release() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        let add = cell(&h, false);
        add.clone().submit(&h).recv().unwrap().unwrap();
        let remove = cell(&h, false);
        let first = h.view().session.project.rev;
        // A second Add was already queued for the same empty cell.
        assert!(add.submit(&h).recv().unwrap().is_err());
        assert_eq!(h.view().session.project.rev, first);
        h.undo().recv().unwrap().unwrap();
        cell(&h, false).submit(&h).recv().unwrap().unwrap();
        // Undo recycled the numeric ID, even the rules are identical.
        assert_eq!(cell(&h, false).route, remove.route);
        let revision = h.view().session.project.rev;
        assert!(remove.submit(&h).recv().unwrap().is_err());
        assert_eq!(h.view().session.project.rev, revision);
        let fresh = cell(&h, false);
        h.submit(Transaction {
            author: Author::User,
            label: "Tempo".into(),
            at: At::Now,
            cmds: vec![Command::SetTempo { bpm: 131.0 }],
        })
        .recv()
        .unwrap()
        .unwrap();
        fresh.submit(&h).recv().unwrap().unwrap();
        assert!(h.view().session.project.routes.is_empty());
    }

    #[test]
    fn groups_are_not_offered_as_midi_destinations_even_when_a_route_names_one() {
        use crate::model::TrackId;
        let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        handle
            .submit(Transaction {
                author: Author::User,
                at: At::Now,
                label: "Make a group".into(),
                cmds: vec![
                    Command::AddTrack {
                        name: "Kick".into(),
                        role: None,
                    },
                    Command::GroupTracks {
                        name: "Drums".into(),
                        tracks: vec![TrackId(0)],
                    },
                ],
            })
            .recv()
            .unwrap()
            .unwrap();
        let studio = Arc::new(studio::Studio {
            routes: vec![Route {
                id: RouteId(0),
                enabled: true,
                rules: vec![],
                from: Endpoint::Virtual {
                    name: "Keys".into(),
                },
                to: Endpoint::Track { track: TrackId(1) },
            }],
            ..Default::default()
        });
        let matrix =
            matrix::Matrix::new(&handle.view(), &RouterStatus::default(), &studio, None, &[]);
        assert!(matches!(matrix.cells[0].column, Spot::Missing(_)));
        assert!(matches!(
            matrix.columns.as_slice(),
            [
                Line {
                    spot: Spot::Track(TrackId(0)),
                    ..
                },
                Line {
                    spot: Spot::Missing(_),
                    ..
                }
            ]
        ));
    }

    #[test]
    fn both_scopes_keep_their_own_draft_and_reject_a_stale_edit() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        cell(&h, false).submit(&h).recv().unwrap().unwrap();
        cell(&h, true).toggle(&h).unwrap();
        let view = h.view();
        let studio = h.shared().studio();
        let matrix = matrix::Matrix::new(&view, &RouterStatus::default(), &studio, None, &[]);
        assert_eq!(matrix.cells.len(), 2);
        assert_eq!(matrix.rows.len(), 1);
        assert_eq!(matrix.columns.len(), 1);
        let project_route = matrix.cells[0].clone();
        let studio_route = matrix.cells[1].clone();
        assert!(project_route.studio.is_none());
        assert!(studio_route.studio.is_some());
        let set_rules = Command::SetRoute {
            route: project_route.route.as_ref().unwrap().id,
            rules: Some(Vec::new()),
            enabled: None,
        };
        project_route.clone().set(&h, None, Some(false)).unwrap();
        assert!(
            project_route
                .send(&h, "Stale rules", set_rules)
                .recv()
                .unwrap()
                .is_err()
        );
        assert!(!h.view().session.project.routes[0].enabled);
        assert!(h.shared().studio().routes[0].enabled);
        studio::update(h.shared(), studio.routes.clone()).unwrap();
        assert!(studio_route.set(&h, None, Some(false)).is_err());
        assert!(h.shared().studio().routes[0].enabled);
    }

    #[test]
    fn the_studio_rechecks_a_reused_route_index_under_its_write_lock() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        let add = cell(&h, true);
        add.clone().toggle(&h).unwrap();
        assert!(add.toggle(&h).is_err());
        let remove = cell(&h, true);
        let replacement = h.shared().studio().routes.clone();
        studio::update(h.shared(), vec![]).unwrap();
        studio::update(h.shared(), replacement.clone()).unwrap();
        assert!(remove.toggle(&h).is_err());
        assert_eq!(h.shared().studio().routes, replacement);
        cell(&h, true).toggle(&h).unwrap();
        assert!(h.shared().studio().routes.is_empty());
    }

    #[test]
    fn rule_edits_report_semantic_errors_before_replacing_the_route() {
        let route = Route {
            id: RouteId(8),
            from: Endpoint::Virtual {
                name: "Keys".into(),
            },
            to: Endpoint::Track {
                track: crate::model::TrackId(2),
            },
            rules: vec![],
            enabled: true,
        };
        let invalid = r#"[{"when":{"channels":[16]},"then":[]}]"#;
        assert!(rules_for(&route, invalid).unwrap_err().contains("channel"));
        assert!(route.rules.is_empty());
        assert_eq!(rules_for(&route, "[]").unwrap(), route.rules);
    }
}
