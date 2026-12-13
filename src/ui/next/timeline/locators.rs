//! The locator flags and loop brace use the same snap grid and axis as placements.
use super::*;
use crate::model::Marker;

#[derive(Clone, Copy)]
enum Part {
    New,
    Start,
    End,
    Body,
}

enum Target {
    Loop(Option<LoopRegion>, Part),
    Marker(Marker),
}

pub(super) struct Menu {
    before: Marker,
    name: String,
    epoch: u64,
}

impl Menu {
    fn applies_to(&self, source: &header::Source<'_>) -> bool {
        self.epoch == source.epoch
            && source
                .project
                .markers
                .iter()
                .any(|m| m.same_target(&self.before))
    }

    fn submit(
        self,
        handle: &Handle,
        label: &str,
        cmd: Command,
    ) -> crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>> {
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: label.into(),
            cmds: vec![cmd],
        };
        handle.submit_checked(
            self.epoch,
            tx,
            "Locator changed while its menu was open",
            move |p| p.markers.iter().any(|m| m.same_target(&self.before)),
        )
    }
}

pub(super) struct Drag {
    target: Target,
    epoch: u64,
    origin: f64,
}

impl Drag {
    fn region(&self, tick: f64, grid: Snap<'_>) -> Option<LoopRegion> {
        let Target::Loop(prior, part) = self.target else {
            return None;
        };
        let snapped = geometry::snap(tick, grid);
        Some(match (prior, part) {
            (Some(r), Part::Start) => LoopRegion {
                start: snapped.min(r.end - 1),
                ..r
            },
            (Some(r), Part::End) => LoopRegion {
                end: snapped.max(r.start + 1),
                ..r
            },
            (Some(r), Part::Body) => {
                let len = r.end - r.start;
                let start = geometry::snap(f64::from(r.start) + tick - self.origin, grid)
                    .min(u32::MAX - len);
                LoopRegion {
                    start,
                    end: start + len,
                }
            }
            _ => {
                let anchor = geometry::snap(self.origin, grid);
                LoopRegion {
                    start: anchor.min(snapped),
                    end: anchor.max(snapped),
                }
            }
        })
    }

    fn marker_tick(&self, marker: &Marker, tick: f64, grid: Snap<'_>) -> u32 {
        geometry::snap(f64::from(marker.tick) + tick - self.origin, grid)
    }

    fn finish(self, timeline: &mut Timeline, tick: f64, grid: Snap<'_>, handle: &Handle) {
        let tx = |label: &str, cmd| Transaction {
            at: At::Now,
            author: Author::User,
            label: label.into(),
            cmds: vec![cmd],
        };
        let outcome = match self.target {
            Target::Loop(before, _) => {
                let Some(region) = self
                    .region(tick, grid)
                    .filter(|r| r.start < r.end && Some(*r) != before)
                else {
                    return;
                };
                handle.submit_checked(
                    self.epoch,
                    tx(
                        "Set loop",
                        Command::SetLoopRegion {
                            region: Some(region),
                        },
                    ),
                    "Loop changed during drag",
                    move |p| p.loop_region == before,
                )
            }
            Target::Marker(ref m) => {
                let to = self.marker_tick(m, tick, grid);
                if to == m.tick {
                    return;
                }
                let before = m.clone();
                handle.submit_checked(
                    self.epoch,
                    tx(
                        "Move locator",
                        Command::MoveMarker {
                            marker: before.id,
                            tick: to,
                        },
                    ),
                    "Locator changed during drag",
                    move |p| p.markers.iter().any(|m| m.same_target(&before)),
                )
            }
        };
        timeline.changes.push(outcome);
    }
}

impl Timeline {
    pub(in crate::ui::next) fn add_at_cursor(&mut self, handle: &Handle, project: &Project) {
        self.command(
            handle,
            "Add locator",
            vec![Command::AddMarker {
                tick: self.cursor,
                name: format!("Locator {}", project.markers.len() + 1),
            }],
        );
    }

    pub(super) fn locator_context(
        &mut self,
        response: &Response,
        axis: Axis,
        source: &header::Source<'_>,
        selection: &mut EditSelection,
    ) {
        if response.secondary_clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let grid = self.grid.snap(source.project.meter());
            self.locator_at = Some((source.epoch, geometry::snap(axis.at(p.x), grid)));
        }
        response.context_menu(|ui| {
            let Some((epoch, tick)) = self.locator_at else {
                ui.close();
                return;
            };
            if epoch != source.epoch {
                ui.close();
                return;
            }
            use super::super::kit::shortcuts::{Action, Create};
            let entry = Action::Create(Create::Locator).entry();
            if kit::button(ui, "timeline.marker.add", entry.label)
                .on_hover_text(entry.tip(ui.ctx()))
                .clicked()
            {
                self.set_insertion(tick, source.project, selection);
                self.add_at_cursor(source.handle, source.project);
                self.locator_at = None;
                ui.close();
            }
        });
    }

    pub(super) fn locators(
        &mut self,
        ui: &Ui,
        axis: Axis,
        source: &header::Source<'_>,
        selection: &mut EditSelection,
    ) {
        let header::Source {
            project,
            handle,
            epoch,
        } = *source;
        let grid = self.grid.snap(project.meter());
        let brace = Rect::from_min_max(
            pos2(axis.rect.left(), axis.rect.top() + SPACE_LG),
            pos2(axis.rect.right(), axis.rect.top() + SPACE_XL),
        );
        let lp = ui.interact(
            brace,
            ui.scope_id().with("timeline.loop.brace"),
            Sense::click_and_drag(),
        );
        named(
            &lp,
            "timeline.loop.brace",
            "Loop brace · drag to create, move or resize",
        );
        self.locator_context(&lp, axis, source, selection);
        let tick = ui.ctx().pointer_latest_pos().map(|pos| axis.at(pos.x));
        if self.ruler_drag.as_ref().is_some_and(|d| d.epoch != epoch) {
            self.ruler_drag = None;
        }
        let flag_stopped = self.flags(ui, axis, source, grid, selection);
        if lp.is_pointer_button_down_on()
            && ui.input(|i| i.pointer.primary_pressed())
            && let Some(p) = lp.interact_pointer_pos()
        {
            let part = Part::at(axis, p.x, project.loop_region);
            self.ruler_drag = Some(Drag {
                epoch,
                target: Target::Loop(project.loop_region, part),
                origin: axis.at(p.x),
            });
        }
        let draft = self.ruler_drag.as_ref().and_then(|d| d.region(tick?, grid));
        if let Some(region) = draft.or(project.loop_region) {
            self.paint_brace(ui, axis, brace, region, project.loop_disabled);
        }
        if (lp.drag_stopped() || flag_stopped)
            && let Some(d) = self.ruler_drag.take()
            && let Some(tick) = tick
        {
            d.finish(self, tick, grid, handle);
        } else if !ui.input(|i| i.pointer.primary_down()) {
            self.ruler_drag = None;
        }
    }
}

impl Timeline {
    fn locator_actions(&mut self, response: &Response, source: &header::Source<'_>) {
        let Some(menu) = &mut self.locator_menu else {
            return;
        };
        let mut action = None;
        egui::Popup::context_menu(response)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                if !menu.applies_to(source) {
                    ui.close();
                    return;
                }
                ui.label("Locator name");
                let field = ui
                    .text_edit_singleline(&mut menu.name)
                    .accessible_name("Locator name");
                probe::identify(&field, "timeline.marker.name");
                let rename = ui
                    .add_enabled_ui(
                        !menu.name.trim().is_empty() && menu.name != menu.before.name,
                        |ui| kit::button(ui, "timeline.marker.rename", "Rename"),
                    )
                    .inner;
                if rename.clicked()
                    || rename.enabled()
                        && field.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                {
                    action = Some((
                        "Rename locator",
                        Command::RenameMarker {
                            marker: menu.before.id,
                            name: menu.name.clone(),
                        },
                    ));
                }
                if kit::button(ui, "timeline.marker.remove", "Remove locator").clicked() {
                    action = Some((
                        "Remove locator",
                        Command::RemoveMarker {
                            marker: menu.before.id,
                        },
                    ));
                }
                if action.is_some() {
                    ui.close();
                }
            });
        if let Some((label, cmd)) = action
            && let Some(menu) = self.locator_menu.take()
        {
            self.changes.push(menu.submit(source.handle, label, cmd));
        }
    }

    fn flags(
        &mut self,
        ui: &Ui,
        axis: Axis,
        source: &header::Source<'_>,
        grid: Snap<'_>,
        selection: &mut EditSelection,
    ) -> bool {
        let row = axis.rect;
        let mut stopped = false;
        let paint = ui.painter_at(row);
        for m in &source.project.markers {
            let at = match (&self.ruler_drag, ui.ctx().pointer_latest_pos()) {
                (Some(d), Some(p)) if matches!(&d.target, Target::Marker(old) if old.same_target(m)) => {
                    d.marker_tick(m, axis.at(p.x), grid)
                }
                _ => m.tick,
            };
            let x = axis.x(at);
            if !(row.left()..row.right()).contains(&x) {
                continue;
            }
            let galley = paint.layout_no_wrap(m.name.clone(), FontId::proportional(CAPTION), TEXT);
            let flag = Rect::from_min_max(
                pos2(x, row.top()),
                pos2(
                    (x + galley.size().x + SPACE_SM * 2.0).min(row.right()),
                    row.top() + SPACE_LG,
                ),
            );
            paint.rect_filled(flag, RADIUS_MARKER, CONTROL);
            paint.vline(x, row.y_range(), Stroke::new(STROKE_WIDTH, TEXT_MUTED));
            paint.with_clip_rect(flag).galley(
                pos2(x + SPACE_SM, flag.center().y - galley.size().y / 2.0),
                galley,
                TEXT,
            );
            let id = format!("timeline.marker.{}", m.id.0);
            let flag = ui.interact(flag, ui.scope_id().with(&id), Sense::click_and_drag());
            named(&flag, &id, &m.name);
            if flag.is_pointer_button_down_on()
                && ui.input(|i| i.pointer.primary_pressed())
                && let Some(p) = flag.interact_pointer_pos()
            {
                self.ruler_drag = Some(Drag {
                    epoch: source.epoch,
                    target: Target::Marker(m.clone()),
                    origin: axis.at(p.x),
                });
            }
            if (flag.is_pointer_button_down_on() || flag.secondary_clicked())
                && ui.input(|i| i.pointer.secondary_pressed())
            {
                self.marker_press = Some(m.clone());
            }
            if flag.secondary_clicked() {
                self.locator_menu = self
                    .marker_press
                    .take()
                    .filter(|before| m.same_target(before))
                    .map(|before| Menu {
                        name: before.name.clone(),
                        before,
                        epoch: source.epoch,
                    });
            }
            if self
                .locator_menu
                .as_ref()
                .is_some_and(|mnu| mnu.before.id == m.id)
            {
                self.locator_actions(&flag, source);
            }
            if flag.clicked() {
                self.set_insertion(m.tick, source.project, selection);
            }
            stopped |= flag.drag_stopped();
        }
        stopped
    }
}

impl Part {
    fn at(axis: Axis, x: f32, region: Option<LoopRegion>) -> Self {
        let Some(r) = region else { return Self::New };
        let start = axis.x(r.start);
        let end = axis.x(r.end);
        let grip = (end - start).min(SPACE_SM * 2.0) / 2.0;
        if (x - start).abs() <= grip {
            Self::Start
        } else if (x - end).abs() <= grip {
            Self::End
        } else if (start..end).contains(&x) {
            Self::Body
        } else {
            Self::New
        }
    }
}

impl Timeline {
    fn paint_brace(&self, ui: &Ui, axis: Axis, brace: Rect, region: LoopRegion, disabled: bool) {
        if let Some(rect) = interval(axis, brace, f64::from(region.start), f64::from(region.end)) {
            let paint = ui.painter_at(brace);
            let color = if self.punch_in || self.punch_out {
                METER_CLIP.gamma_multiply(0.55)
            } else if disabled {
                LINE
            } else {
                LINE_STRONG
            };
            paint.rect_filled(rect, RADIUS_MARKER, color);
            marker(ui, "timeline.loop.region", "Move loop", rect);
            for (id, x, name) in [
                ("start", axis.x(region.start), "Loop start"),
                ("end", axis.x(region.end), "Loop end"),
            ] {
                if brace.x_range().contains(x) {
                    let punch = if id == "start" {
                        self.punch_in
                    } else {
                        self.punch_out
                    };
                    paint.vline(
                        x,
                        rect.y_range(),
                        Stroke::new(STROKE_WIDTH, if punch { METER_CLIP } else { TEXT }),
                    );
                    let hit = Rect::from_center_size(
                        pos2(x, rect.center().y),
                        vec2(SPACE_SM, rect.height()),
                    )
                    .intersect(brace);
                    marker(ui, &format!("timeline.loop.brace.{id}"), name, hit);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::Session, conductor};
    use std::time::Duration;

    #[test]
    fn drag_and_open_menu_keep_the_pressed_locator_after_identical_id_reuse() {
        let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        let wait = Duration::from_secs(2);
        let add = Command::AddMarker {
            tick: 100,
            name: "Verse".into(),
        };
        let send = |cmd| {
            handle
                .submit(Transaction {
                    at: At::Now,
                    author: Author::Api,
                    label: "Setup".into(),
                    cmds: vec![cmd],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap()
        };
        send(add.clone());
        let view = handle.view();
        let pressed = view.session.project.markers[0].clone();
        let epoch = view.epoch();
        let menu = |before: Marker| Menu {
            name: before.name.clone(),
            before,
            epoch,
        };
        let stale_menu = menu(pressed.clone());
        let drag = Drag {
            target: Target::Marker(pressed.clone()),
            epoch,
            origin: 100.0,
        };
        handle.undo().recv_timeout(wait).unwrap().unwrap();
        send(add);
        let replacement = handle.view();
        let current = &replacement.session.project.markers[0];
        assert_eq!(&pressed, current);
        let source = header::Source {
            project: &replacement.session.project,
            handle: &handle,
            epoch,
        };
        assert!(!stale_menu.applies_to(&source));
        // Even if replacement occurred *after* the popup's frame check, the conductor rejects it.
        assert!(
            stale_menu
                .submit(
                    &handle,
                    "Remove",
                    Command::RemoveMarker { marker: pressed.id }
                )
                .recv_timeout(wait)
                .unwrap()
                .is_err()
        );
        let mut timeline = Timeline::default();
        drag.finish(&mut timeline, 400.0, Snap::Ticks(100), &handle);
        assert!(
            timeline
                .changes
                .pop()
                .unwrap()
                .recv_timeout(wait)
                .unwrap()
                .is_err()
        );
        assert_eq!(
            handle.view().session.project.rev,
            replacement.session.project.rev
        );
        let new_menu = menu(current.clone());
        send(Command::AddMarker {
            tick: 500,
            name: "Bridge".into(),
        });
        new_menu
            .submit(
                &handle,
                "Rename",
                Command::RenameMarker {
                    marker: current.id,
                    name: "Verse A".into(),
                },
            )
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
        assert_eq!(handle.view().session.project.markers[0].name, "Verse A");
    }

    #[test]
    fn release_cannot_replace_a_concurrent_loop_or_locator_edit() {
        let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        let send = |cmds| {
            handle
                .submit(Transaction {
                    author: Author::Api,
                    at: At::Now,
                    label: "Set up".into(),
                    cmds,
                })
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        let initial = LoopRegion {
            start: 100,
            end: 1000,
        };
        send(vec![
            Command::SetLoopRegion {
                region: Some(initial),
            },
            Command::AddMarker {
                tick: 100,
                name: "Verse".into(),
            },
        ]);
        let view = handle.view();
        let marker = view.session.project.markers[0].clone();
        let replacement = LoopRegion {
            start: 600,
            end: 2000,
        };
        send(vec![
            Command::SetLoopRegion {
                region: Some(replacement),
            },
            Command::MoveMarker {
                marker: marker.id,
                tick: 900,
            },
        ]);
        let rev = handle.view().session.project.rev;
        let mut timeline = Timeline::default();
        for target in [
            Target::Loop(Some(initial), Part::Body),
            Target::Marker(marker),
        ] {
            Drag {
                target,
                epoch: view.epoch(),
                origin: 100.0,
            }
            .finish(&mut timeline, 1600.0, Snap::Ticks(100), &handle);
            assert!(
                timeline
                    .changes
                    .pop()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .is_err()
            );
        }
        let current = handle.view();
        assert_eq!(current.session.project.rev, rev);
        assert_eq!(current.session.project.loop_region, Some(replacement));
        assert_eq!(current.session.project.markers[0].tick, 900);
    }
}
