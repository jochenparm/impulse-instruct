//! The routing matrix, for the window to mount.  Sources run down the side
//! (ports that send MIDI, and Kapellmeister's virtual ports), destinations
//! along the top (ports that take MIDI, and the virtual ports).  Clicking a
//! cell routes its row to its column, or removes that route: in the
//! project, or in the studio, whose routes outlive projects.  Below, each
//! route can be switched off and on, removed, and its rules edited as
//! JSON.  Network sessions (`rtpmidid`) are marked; ports a route names
//! that are missing now show greyed.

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
use crate::ui::{next::kit, probe};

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
            && routes.iter().find(|r| here(&r.from, &r.to)) == self.route.as_ref()
    }

    fn toggle(self, handle: &Handle) -> Result<(), String> {
        if let Some(version) = &self.studio {
            studio::edit_if(
                handle.shared(),
                |now| {
                    let view = handle.view();
                    Arc::ptr_eq(&version.0, now)
                        && self.matches(
                            &view,
                            &handle.shared().routing(),
                            &view.session.project,
                            &now.routes,
                        )
                },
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

struct Matrix<'a> {
    view: &'a View,
    studio: Option<StudioVersion>,
    routes: &'a [Route],
    spots: &'a [(Spot, Spot)],
}

/// The line a route's end lands on: the port it resolves to (whichever
/// way it is named), our virtual port, or the missing name.
fn spot(status: &RouterStatus, project: &Project, end: &Endpoint, sending: bool) -> Spot {
    match end {
        Endpoint::Virtual { name } => Spot::Virtual(name.clone()),
        Endpoint::Track { track } if !sending && project.track(*track).is_some() => {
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
    /// The matrix edits the studio's routes (else the project's).
    studio: bool,
    /// Virtual ports named here but not routed yet.
    new_ports: Vec<String>,
    new_port: String,
    /// The route whose rules are open, and their text.
    editing: Option<(bool, RouteId, String)>,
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
        let project = &view.session.project;
        let shared = handle.shared();
        let status = shared.routing();
        let studio = shared.studio();
        ui.heading("MIDI routing");
        if status.client.is_none() {
            ui.weak("No ALSA sequencer: routes wait.");
        }
        ui.horizontal_wrapped(|ui| {
            probe::identify(
                &ui.selectable_value(&mut self.studio, false, "Project routes"),
                "studio.routing.scope.project",
            );
            probe::identified(ui.selectable_value(&mut self.studio, true, "Studio routes"), "studio.routing.scope.studio")
                .on_hover_text("Studio routes run before project routes and outlive projects. A track destination follows the same track ID in the open project.");
            ui.add_space(12.0);
            let name = TextEdit::singleline(&mut self.new_port)
                .hint_text("Virtual port")
                .desired_width(110.0);
            probe::identify(&ui.add(name).accessible_name("Virtual port"), "studio.virtual-port.name");
            if kit::button(ui, "studio.virtual-port.add", "+ Port").clicked() && !self.new_port.trim().is_empty() {
                self.new_ports.push(self.new_port.trim().to_string());
                self.new_port.clear();
            }
        });
        let routes = match self.studio {
            true => &studio.routes,
            false => &project.routes,
        };
        let mut virtuals: Vec<String> = status
            .virtual_ports
            .iter()
            .map(|v| v.name.clone())
            .collect();
        virtuals.extend(self.new_ports.iter().cloned());
        virtuals.sort();
        virtuals.dedup();
        let virtual_lines = || {
            virtuals.iter().map(|name| Line {
                spot: Spot::Virtual(name.clone()),
                end: Endpoint::Virtual { name: name.clone() },
                label: format!("{name} (ours)"),
            })
        };
        let mut rows = port_lines(&status, true);
        rows.extend(virtual_lines());
        let mut columns = port_lines(&status, false);
        columns.extend(virtual_lines());
        columns.extend(project.tracks.iter().map(|t| Line {
            spot: Spot::Track(t.id),
            end: Endpoint::Track { track: t.id },
            label: format!("{} (track)", t.name),
        }));
        // Where each route sits: (from, to).
        let spots: Vec<(Spot, Spot)> = routes
            .iter()
            .map(|r| {
                let from = spot(&status, project, &r.from, true);
                (from, spot(&status, project, &r.to, false))
            })
            .collect();
        for (r, (from, to)) in routes.iter().zip(&spots) {
            for (lines, at, end) in [(&mut rows, from, &r.from), (&mut columns, to, &r.to)] {
                if !lines.iter().any(|l| l.spot == *at) {
                    lines.push(Line {
                        spot: at.clone(),
                        end: end.clone(),
                        label: format!("{} (missing)", end.label()),
                    });
                }
            }
        }
        if rows.is_empty() || columns.is_empty() {
            ui.weak("No ports to route.");
        } else {
            ScrollArea::both()
                .id_salt("routing_matrix")
                .max_height(260.0)
                .show(ui, |ui| {
                    let matrix = Matrix {
                        view,
                        studio: self.studio.then(|| StudioVersion(studio.clone())),
                        routes,
                        spots: &spots,
                    };
                    self.matrix(ui, &rows, &columns, matrix, handle);
                });
        }
        let states: Vec<&RouteState> = status
            .routes
            .iter()
            .filter(|r| r.studio == self.studio)
            .collect();
        ui.add_space(6.0);
        for route in routes {
            ui.push_id(("route", self.studio, route.id), |ui| {
                let state = states.iter().find(|s| s.id == route.id);
                self.route_row(ui, route, state.copied(), routes, view, handle);
            });
        }
    }

    fn matrix(
        &mut self,
        ui: &mut Ui,
        rows: &[Line],
        columns: &[Line],
        matrix: Matrix<'_>,
        handle: &Handle,
    ) {
        Grid::new("routing_grid").striped(true).show(ui, |ui| {
            ui.strong("From / to");
            let missing = |l: &Line| matches!(l.spot, Spot::Missing(_));
            for c in columns {
                let color = if missing(c) {
                    ui.visuals().weak_text_color()
                } else {
                    ui.visuals().text_color()
                };
                let short: String = c.label.chars().take(14).collect();
                ui.label(RichText::new(short).small().color(color))
                    .on_hover_text(&c.label);
            }
            ui.end_row();
            for r in rows {
                let color = if missing(r) {
                    ui.visuals().weak_text_color()
                } else {
                    ui.visuals().text_color()
                };
                ui.label(RichText::new(&r.label).color(color));
                for c in columns {
                    if r.end == c.end {
                        ui.label("");
                        continue;
                    }
                    let here = |(from, to): &(Spot, Spot)| *from == r.spot && *to == c.spot;
                    let found = matrix
                        .spots
                        .iter()
                        .position(here)
                        .map(|at| &matrix.routes[at]);
                    let cell = kit::route_button(
                        ui,
                        &format!("route.{}.{}", r.end, c.end),
                        &r.label,
                        &c.label,
                        found.map(|route| route.enabled),
                    );
                    let target = || Cell {
                        epoch: matrix.view.epoch(),
                        cursor: matrix.view.cursor_revision,
                        studio: matrix.studio.clone(),
                        from: r.end.clone(),
                        to: c.end.clone(),
                        row: r.spot.clone(),
                        column: c.spot.clone(),
                        route: found.cloned(),
                    };
                    if kit::clicked_on(&cell, target())
                        && let Err(why) = target().toggle(handle)
                    {
                        self.error = Some(why);
                    }
                }
                ui.end_row();
            }
        });
    }

    fn remove(&mut self, id: RouteId, routes: &[Route], handle: &Handle) {
        if !self.studio {
            handle.user("Remove MIDI route", Command::RemoveRoute { route: id });
            return;
        }
        let next = routes.iter().filter(|r| r.id != id).cloned().collect();
        self.save_studio(next, handle);
    }

    fn save_studio(&mut self, routes: Vec<Route>, handle: &Handle) {
        if let Err(why) = studio::update(handle.shared(), routes) {
            log::warn!("MIDI: studio not changed: {why}");
            self.error = Some(why);
        }
    }

    /// A route: where from and to, how it runs, its switch and its rules.
    fn route_row(
        &mut self,
        ui: &mut Ui,
        route: &Route,
        state: Option<&RouteState>,
        routes: &[Route],
        view: &View,
        handle: &Handle,
    ) {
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
            kit::activity_light(
                ui,
                &format!("route.{}.activity", route.id.0),
                state.is_some_and(|s| s.live),
            );
            ui.label(format!("{} → {}", route.from.label(), route.to.label()));
            probe::identify(
                &ui.label(
                    RichText::new(how)
                        .small()
                        .color(ui.visuals().weak_text_color()),
                ),
                &format!("route.{}.status", route.id.0),
            );
            let switch = if route.enabled { "Off" } else { "On" };
            if kit::button(ui, &format!("route.{}.enabled", route.id.0), switch).clicked() {
                self.set(route.id, None, Some(!route.enabled), routes, handle);
            }
            let rules = format!("Rules ({})", route.rules.len());
            let open = self
                .editing
                .as_ref()
                .is_some_and(|(s, id, _)| *s == self.studio && *id == route.id);
            if probe::identified(
                ui.selectable_label(open, rules),
                &format!("route.{}.rules", route.id.0),
            )
            .clicked()
            {
                self.error = None;
                self.editing = match open {
                    true => None,
                    false => Some((self.studio, route.id, rules_text(&route.rules))),
                };
            }
            if kit::button(ui, &format!("route.{}.remove", route.id.0), "Remove").clicked() {
                self.remove(route.id, routes, handle);
            }
        });
        let Some((_, _, text)) = self
            .editing
            .as_mut()
            .filter(|(s, id, _)| *s == self.studio && *id == route.id)
        else {
            return;
        };
        let revision = if self.studio {
            router::Revision::Studio(Arc::downgrade(&handle.shared().studio()))
        } else {
            router::Revision::Project(view.cursor_revision)
        };
        let stats = handle
            .shared()
            .monitor
            .traffic(view.epoch(), revision, route.id);
        traffic(ui, route.id, stats);
        let editor = ui.add(
            TextEdit::multiline(text)
                .code_editor()
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );
        probe::identify(
            &editor.accessible_name("Route rules JSON"),
            &format!("route.{}.rules.json", route.id.0),
        );
        if kit::button(
            ui,
            &format!("route.{}.rules.apply", route.id.0),
            "Apply rules",
        )
        .clicked()
        {
            match rules_for(route, text) {
                Ok(rules) => {
                    self.error = None;
                    self.set(route.id, Some(rules), None, routes, handle);
                }
                Err(why) => self.error = Some(why),
            }
        }
        if let Some(why) = &self.error {
            probe::identify(
                &ui.label(
                    RichText::new(why)
                        .small()
                        .color(ui.visuals().error_fg_color),
                ),
                &format!("route.{}.rules.error", route.id.0),
            );
        }
    }

    fn set(
        &mut self,
        id: RouteId,
        rules: Option<Vec<Rule>>,
        enabled: Option<bool>,
        routes: &[Route],
        handle: &Handle,
    ) {
        if !self.studio {
            let cmd = Command::SetRoute {
                route: id,
                rules,
                enabled,
            };
            handle.user("Change MIDI route", cmd);
            return;
        }
        let mut next = routes.to_vec();
        if let Some(route) = next.iter_mut().find(|r| r.id == id) {
            if let Some(rules) = rules {
                route.rules = rules;
            }
            if let Some(enabled) = enabled {
                route.enabled = enabled;
            }
        }
        self.save_studio(next, handle);
    }
}

fn traffic(ui: &mut Ui, id: RouteId, counts: crate::midi::monitor::Counts) {
    ui.horizontal_wrapped(|ui| {
        ui.strong("Last 10 seconds");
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
