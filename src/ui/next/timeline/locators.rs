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

pub(super) struct Drag {
    target: Target,
    epoch: u64,
    origin: f64,
}

impl Drag {
    fn region(&self, tick: f64, grid: u32) -> Option<LoopRegion> {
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

    fn marker_tick(&self, marker: &Marker, tick: f64, grid: u32) -> u32 {
        geometry::snap(f64::from(marker.tick) + tick - self.origin, grid)
    }

    fn finish(self, timeline: &mut Timeline, tick: f64, grid: u32, handle: &Handle) {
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
                timeline.loop_region = region;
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
                    move |p| p.markers.contains(&before),
                )
            }
        };
        timeline.changes.push(outcome);
    }
}

impl Timeline {
    pub(super) fn locators(
        &mut self,
        ui: &Ui,
        axis: Axis,
        markers: Rect,
        brace: Rect,
        source: &header::Source<'_>,
    ) {
        let header::Source {
            project,
            handle,
            epoch,
        } = *source;
        let grid = self
            .grid
            .ticks(project.tempo.bar_ticks(), project.tempo.num);
        let loc = ui.interact(
            markers,
            ui.scope_id().with("timeline.markers"),
            Sense::click_and_drag(),
        );
        named(
            &loc,
            "timeline.markers",
            "Locators · select a flag or drag it to move",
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
        let origin = ui.input(|i| i.pointer.press_origin());
        let tick = ui.ctx().pointer_latest_pos().map(|pos| axis.at(pos.x));
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        if self.ruler_drag.as_ref().is_some_and(|d| d.epoch != epoch) {
            self.ruler_drag = None;
        }
        let hit = self.flags(
            ui,
            Axis {
                rect: markers,
                ..axis
            },
            project,
            origin.or(loc.interact_pointer_pos()),
            grid,
        );
        if loc.secondary_clicked() {
            self.locator_menu = hit.map(|m| Menu {
                before: m.clone(),
                name: m.name.clone(),
                epoch,
            });
        }
        self.locator_actions(&loc, source);
        if loc.clicked()
            && let Some(m) = hit
        {
            self.cursor = m.tick;
        }
        if pressed && let Some(p) = origin {
            let target = if loc.is_pointer_button_down_on() {
                hit.map(|m| Target::Marker(m.clone()))
            } else if lp.is_pointer_button_down_on() {
                let part = Part::at(axis, p.x, project.loop_region);
                Some(Target::Loop(project.loop_region, part))
            } else {
                None
            };
            self.ruler_drag = target.map(|target| Drag {
                epoch,
                target,
                origin: axis.at(p.x),
            });
        }
        let draft = self.ruler_drag.as_ref().and_then(|d| d.region(tick?, grid));
        if let Some(region) = draft.or(project.loop_region) {
            paint_brace(ui, axis, brace, region);
        }
        if (lp.drag_stopped() || loc.drag_stopped())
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
                if menu.epoch != source.epoch || !source.project.markers.contains(&menu.before) {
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
        if let Some((label, cmd)) = action {
            let before = menu.before.clone();
            let tx = Transaction {
                author: Author::User,
                at: At::Now,
                label: label.into(),
                cmds: vec![cmd],
            };
            self.changes.push(source.handle.submit_checked(
                menu.epoch,
                tx,
                "Locator changed while its menu was open",
                move |p| p.markers.contains(&before),
            ));
            self.locator_menu = None;
        }
    }

    fn flags<'a>(
        &self,
        ui: &Ui,
        axis: Axis,
        project: &'a Project,
        pointer: Option<egui::Pos2>,
        grid: u32,
    ) -> Option<&'a Marker> {
        let row = axis.rect;
        let paint = ui.painter_at(row);
        let mut hit = None;
        for m in &project.markers {
            let at = match (&self.ruler_drag, ui.ctx().pointer_latest_pos()) {
                (Some(d), Some(p)) if matches!(&d.target, Target::Marker(old) if old == m) => {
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
                    row.bottom() - SPACE_XS,
                ),
            );
            paint.rect_filled(flag, RADIUS_MARKER, CONTROL);
            paint.vline(x, row.y_range(), Stroke::new(STROKE_WIDTH, TEXT_MUTED));
            paint.with_clip_rect(flag).galley(
                pos2(x + SPACE_SM, flag.center().y - galley.size().y / 2.0),
                galley,
                TEXT,
            );
            marker(ui, &format!("timeline.marker.{}", m.id.0), &m.name, flag);
            if pointer.is_some_and(|p| flag.contains(p)) {
                hit = Some(m);
            }
        }
        hit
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

fn paint_brace(ui: &Ui, axis: Axis, brace: Rect, region: LoopRegion) {
    if let Some(rect) = interval(axis, brace, f64::from(region.start), f64::from(region.end)) {
        let paint = ui.painter_at(brace);
        paint.hline(
            rect.x_range(),
            rect.center().y,
            Stroke::new(STROKE_WIDTH, TEXT_MUTED),
        );
        marker(ui, "timeline.loop.region", "Move loop", rect);
        for (id, x, name) in [
            ("start", axis.x(region.start), "Loop start"),
            ("end", axis.x(region.end), "Loop end"),
        ] {
            if brace.x_range().contains(x) {
                paint.vline(x, rect.y_range(), Stroke::new(STROKE_WIDTH, TEXT));
                let hit =
                    Rect::from_center_size(pos2(x, rect.center().y), vec2(SPACE_SM, rect.height()))
                        .intersect(brace);
                marker(ui, &format!("timeline.loop.{id}"), name, hit);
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
            .finish(&mut timeline, 1600.0, 100, &handle);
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
