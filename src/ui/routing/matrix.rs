//! Group routes by their resolved endpoints. Two routes at the same
//! crossing keep independent buttons even if they have the same endpoints.
use super::*;

pub(super) struct Matrix {
    pub rows: Vec<Line>,
    pub columns: Vec<Line>,
    pub cells: Vec<Cell>,
    epoch: u64,
    cursor: u64,
    studio: Option<StudioVersion>,
}

impl Matrix {
    pub(super) fn new(
        view: &View,
        status: &RouterStatus,
        studio: &Arc<studio::Studio>,
        scope: Option<bool>,
        new_ports: &[String],
    ) -> Self {
        let project = &view.session.project;
        let mut virtuals: Vec<String> = status
            .virtual_ports
            .iter()
            .map(|v| v.name.clone())
            .collect();
        virtuals.extend(new_ports.iter().cloned());
        virtuals.sort();
        virtuals.dedup();
        let virtual_lines = || {
            virtuals.iter().map(|name| Line {
                spot: Spot::Virtual(name.clone()),
                end: Endpoint::Virtual { name: name.clone() },
                label: format!("{name} (ours)"),
            })
        };
        let mut rows = port_lines(status, true);
        rows.extend(virtual_lines());
        let mut columns: Vec<_> = project
            .tracks
            .iter()
            .map(|t| Line {
                spot: Spot::Track(t.id),
                end: Endpoint::Track { track: t.id },
                label: t.name.clone(),
            })
            .collect();
        columns.extend(port_lines(status, false));
        columns.extend(virtual_lines());
        let mut cells = Vec::new();
        for (in_studio, routes) in [(false, &project.routes), (true, &studio.routes)] {
            if scope.is_some_and(|scope| scope != in_studio) {
                continue;
            }
            for route in routes {
                let row = spot(status, project, &route.from, true);
                let column = spot(status, project, &route.to, false);
                for (lines, at, end) in [
                    (&mut rows, &row, &route.from),
                    (&mut columns, &column, &route.to),
                ] {
                    if !lines.iter().any(|l| l.spot == *at) {
                        lines.push(Line {
                            spot: at.clone(),
                            end: end.clone(),
                            label: format!("{} (missing)", end.label()),
                        });
                    }
                }
                cells.push(Cell {
                    epoch: view.epoch(),
                    cursor: view.cursor_revision,
                    studio: in_studio.then(|| StudioVersion(studio.clone())),
                    from: route.from.clone(),
                    to: route.to.clone(),
                    row,
                    column,
                    route: Some(route.clone()),
                });
            }
        }
        Self {
            rows,
            columns,
            cells,
            epoch: view.epoch(),
            cursor: view.cursor_revision,
            studio: (scope == Some(true)).then(|| StudioVersion(studio.clone())),
        }
    }

    fn empty(&self, r: &Line, c: &Line) -> Cell {
        Cell {
            epoch: self.epoch,
            cursor: self.cursor,
            studio: self.studio.clone(),
            from: r.end.clone(),
            to: c.end.clone(),
            row: r.spot.clone(),
            column: c.spot.clone(),
            route: None,
        }
    }

    pub(super) fn show(&self, ui: &mut Ui, routing: &mut Routing, handle: &Handle) {
        if self.rows.is_empty() || self.columns.is_empty() {
            ui.weak("Connect a MIDI device or name a virtual port to start routing.");
        } else {
            ScrollArea::both()
                .id_salt("routing_matrix")
                .max_height(
                    (ui.available_height() * 0.4)
                        .clamp(tokens::MONITOR_TIME, tokens::DETAIL_HEIGHT),
                )
                .show(ui, |ui| {
                    Grid::new("routing_grid")
                        .spacing(egui::Vec2::splat(tokens::SPACE_XS))
                        .show(ui, |ui| self.grid(ui, routing, handle));
                });
            ui.horizontal_wrapped(|ui| {
                ui.weak("Dot · Project     Square · Studio     Ring · Off");
                ui.colored_label(tokens::METER_HOT, "Dashed · Port missing");
                ui.weak("Right-click a route to edit");
            });
        }
    }

    fn grid(&self, ui: &mut Ui, routing: &mut Routing, handle: &Handle) {
        ui.weak("From");
        for c in &self.columns {
            ui.allocate_ui_with_layout(
                egui::vec2(tokens::MONITOR_TIME, tokens::ROW_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_width(tokens::MONITOR_TIME);
                    if matches!(c.spot, Spot::Port(_)) {
                        ui.label(Icon::Devices.text());
                    }
                    ui.add(egui::Label::new(RichText::new(&c.label).strong()).truncate())
                        .on_hover_text(&c.label);
                },
            );
        }
        ui.end_row();
        for r in &self.rows {
            ui.allocate_ui_with_layout(
                egui::vec2(tokens::MONITOR_PORT, tokens::SPACE_XXXL),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_width(tokens::MONITOR_PORT);
                    let ink = if matches!(r.spot, Spot::Missing(_)) {
                        tokens::METER_HOT
                    } else {
                        tokens::TEXT
                    };
                    ui.label(Icon::MidiIn.text().color(ink));
                    ui.add(egui::Label::new(RichText::new(&r.label).color(ink)).truncate())
                        .on_hover_text(&r.label);
                },
            );
            for c in &self.columns {
                if r.end == c.end {
                    ui.label("");
                    continue;
                }
                self.crossing(ui, routing, handle, r, c);
            }
            ui.end_row();
        }
    }

    fn crossing(&self, ui: &mut Ui, routing: &mut Routing, handle: &Handle, r: &Line, c: &Line) {
        let mut at = self
            .cells
            .iter()
            .filter(|target| target.row == r.spot && target.column == c.spot)
            .peekable();
        let mut button = |ui: &mut Ui, index: usize, target: &Cell| {
            let mut id = format!("route.{}.{}", r.end, c.end);
            if index > 0 {
                id.push_str(&format!(".{index}"));
            }
            let mark = kit::RouteMark {
                enabled: target.route.as_ref().map(|route| route.enabled),
                studio: target.studio.is_some(),
                missing: matches!(r.spot, Spot::Missing(_)) || matches!(c.spot, Spot::Missing(_)),
                selected: routing
                    .editing
                    .as_ref()
                    .is_some_and(|e| e.target == *target),
            };
            let response = kit::route_button(ui, &id, &r.label, &c.label, mark);
            if kit::clicked_on(&response, target.clone()) {
                routing.error = target.clone().toggle(handle).err();
            }
            if response.secondary_clicked() && target.route.is_some() {
                routing.editing = Some(Editor::new(target.clone()));
            }
        };
        match at.next() {
            None => button(ui, 0, &self.empty(r, c)),
            Some(first) if at.peek().is_none() => button(ui, 0, first),
            Some(first) => {
                ui.horizontal(|ui| {
                    button(ui, 0, first);
                    for (i, target) in at.enumerate() {
                        button(ui, i + 1, target);
                    }
                });
            }
        }
    }
}
