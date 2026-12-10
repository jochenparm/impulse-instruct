//! Clip automation uses the same plain parameter values as the instrument panel.
use std::sync::Arc;

use egui::{ComboBox, DragValue, Sense, Stroke, Ui, pos2, vec2};
use km_ipc::wire::ParamInfo;

use super::{instrument::plain_value, theme, timeline::TimeAxis};
use crate::command::Command;
use crate::conductor::Handle;
use crate::engine::params::Parameters;
use crate::model::{AutoPoint, Clip, ClipId, InsertId, PPQ, ParamTarget, Track};

#[derive(Default)]
pub(super) struct Lane {
    active: Option<(ClipId, ParamTarget)>,
    selected: Option<u32>,
    tick: u32,
    value: f64,
    filter: String,
}

type Bank = (Option<InsertId>, Arc<Parameters>);

fn parameter(banks: &[Bank], target: ParamTarget) -> Option<&ParamInfo> {
    banks
        .iter()
        .find(|(slot, _)| *slot == target.insert)?
        .1
        .get(target.id)
}

fn label(target: ParamTarget, info: Option<&ParamInfo>) -> String {
    let slot = target
        .insert
        .map_or_else(|| "Instrument".into(), |id| format!("Insert {}", id.0));
    match info {
        Some(p) if !p.group.is_empty() => format!("{slot} / {} / {}", p.group, p.name),
        Some(p) => format!("{slot} / {}", p.name),
        None => format!("{slot} / parameter {}", target.id),
    }
}

fn edit_points(
    points: &[AutoPoint],
    selected: Option<u32>,
    new: Option<AutoPoint>,
) -> Vec<AutoPoint> {
    let mut edited = points.to_vec();
    edited.retain(|p| Some(p.tick) != selected && new.is_none_or(|n| p.tick != n.tick));
    if let Some(point) = new {
        let index = edited.partition_point(|p| p.tick < point.tick);
        edited.insert(index, point);
    }
    edited
}

impl Lane {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        track: &Track,
        clip: &Clip,
        playhead: Option<u32>,
        handle: &Handle,
    ) {
        let shared = handle.shared();
        let instrument = track
            .instrument
            .as_ref()
            .and_then(|i| shared.controls(track.id, &i.plugin))
            .map(|bank| (None, bank));
        let inserts = track.inserts.iter().filter_map(|i| {
            shared
                .insert_controls(i.id)
                .filter(|bank| bank.plugin == i.plugin)
                .map(|bank| (Some(i.id), bank))
        });
        let banks: Vec<_> = instrument.into_iter().chain(inserts).collect();
        let Some(target) = self.choose_target(ui, clip, &banks) else {
            self.active = None;
            ui.label("Load an instrument or insert with automatable parameters to start a lane.");
            return;
        };
        let info = parameter(&banks, target);
        let points = clip
            .automation
            .iter()
            .find(|a| a.target == target)
            .map_or(&[][..], |lane| lane.points.as_slice());
        if self.active != Some((clip.id, target)) {
            self.active = Some((clip.id, target));
            self.selected = points.first().map(|p| p.tick);
            self.tick = self.selected.unwrap_or(0);
            self.value = points
                .first()
                .map_or_else(|| info.map_or(0.0, |p| p.value), |p| p.value);
        }
        let length = clip.len.max(1);
        self.tick = self.tick.min(length - 1);
        self.selected = self
            .selected
            .filter(|s| points.iter().any(|p| p.tick == *s));
        ui.horizontal_wrapped(|ui| {
            let previous = self.selected;
            ComboBox::from_id_salt("automation_point")
                .selected_text(
                    previous.map_or_else(|| "New point".into(), |t| format!("Point {t}")),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.selected, None, "New point");
                    for p in points {
                        ui.selectable_value(
                            &mut self.selected,
                            Some(p.tick),
                            format!("{} · {}", p.tick, p.value),
                        );
                    }
                });
            if previous != self.selected
                && let Some(p) = points.iter().find(|p| Some(p.tick) == self.selected)
            {
                self.tick = p.tick;
                self.value = p.value;
            }
            ui.label("Tick");
            ui.add(DragValue::new(&mut self.tick).range(0..=length - 1));
            ui.label("Value");
            let mut field = DragValue::new(&mut self.value).speed(0.01);
            if let Some(p) = info {
                field = field.range(p.min..=p.max).speed((p.max - p.min) / 200.0);
                if !p.unit.is_empty() {
                    field = field.suffix(format!(" {}", p.unit));
                }
            }
            ui.add(field);
            let add = ui.button("Apply point").clicked();
            let remove = ui
                .add_enabled(self.selected.is_some(), egui::Button::new("Remove point"))
                .clicked();
            if add || remove {
                if let Some(p) = info
                    && p.steps > 0
                {
                    self.value = plain_value(p, ((self.value - p.min) / (p.max - p.min)) as f32);
                }
                let new = add.then_some(AutoPoint {
                    tick: self.tick,
                    value: self.value,
                });
                let edited = edit_points(points, self.selected, new);
                if edited != points {
                    handle.user(
                        "Edit automation point",
                        Command::SetAutomation {
                            clip: clip.id,
                            target,
                            points: edited,
                        },
                    );
                }
                self.selected = new.map(|p| p.tick);
            }
        });
        ui.weak("Click to place or select a point, then apply.");
        self.graph(ui, length, points, info, playhead);
    }

    fn choose_target(&mut self, ui: &mut Ui, clip: &Clip, banks: &[Bank]) -> Option<ParamTarget> {
        let saved = |target| clip.automation.iter().find(|a| a.target == target);
        let previous = self
            .active
            .filter(|(id, t)| {
                *id == clip.id
                    && (saved(*t).is_some() || parameter(banks, *t).is_some_and(|p| p.automatable))
            })
            .map(|(_, t)| t)
            .or_else(|| clip.automation.first().map(|a| a.target))
            .or_else(|| {
                banks.iter().find_map(|(slot, bank)| {
                    bank.info
                        .iter()
                        .find(|p| p.automatable)
                        .map(|p| ParamTarget {
                            insert: *slot,
                            id: p.id,
                        })
                })
            });
        let mut choice = previous?;
        ComboBox::from_id_salt(("automation_parameter", clip.id))
            .width(ui.available_width())
            .truncate()
            .selected_text(label(choice, parameter(banks, choice)))
            .show_ui(ui, |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Find a parameter"));
                let filter = self.filter.to_lowercase();
                for a in &clip.automation {
                    let name = label(a.target, parameter(banks, a.target));
                    if name.to_lowercase().contains(&filter) {
                        ui.selectable_value(&mut choice, a.target, format!("{name} (lane)"));
                    }
                }
                for (slot, bank) in banks {
                    for p in bank.info.iter().filter(|p| p.automatable) {
                        let target = ParamTarget {
                            insert: *slot,
                            id: p.id,
                        };
                        let name = label(target, Some(p));
                        if saved(target).is_none() && name.to_lowercase().contains(&filter) {
                            ui.selectable_value(&mut choice, target, name);
                        }
                    }
                }
            });
        Some(choice)
    }

    fn graph(
        &mut self,
        ui: &mut Ui,
        length: u32,
        points: &[AutoPoint],
        info: Option<&ParamInfo>,
        playhead: Option<u32>,
    ) {
        let (min, max) = info.map_or_else(
            || {
                points.iter().fold((0.0_f64, 1.0_f64), |(min, max), p| {
                    (min.min(p.value), max.max(p.value))
                })
            },
            |p| (p.min, p.max),
        );
        let (bounds, response) = ui.allocate_exact_size(
            vec2(
                ui.available_width().max(1.0),
                ui.available_height().clamp(62.0, 320.0),
            ),
            Sense::click(),
        );
        let rect = bounds.shrink(5.0);
        if !rect.is_positive() {
            return;
        }
        let painter = ui.painter_at(bounds);
        painter.rect_filled(bounds, 0.0, theme::PIT);
        let axis = TimeAxis {
            first: 0,
            span: u64::from(length),
        };
        let x = |tick| axis.x(rect, u64::from(tick));
        let y = |value: f64| {
            rect.bottom() - (((value - min) / (max - min)).clamp(0.0, 1.0) as f32) * rect.height()
        };
        let beats = length.div_ceil(PPQ);
        for beat in (0..beats).step_by(beats.div_ceil(16).max(1) as usize) {
            painter.vline(
                x(beat * PPQ),
                rect.y_range(),
                Stroke::new(1.0, theme::SLATE),
            );
        }
        let stroke = Stroke::new(1.5, theme::FOG);
        if let Some(first) = points.first() {
            let mut previous = pos2(rect.left(), y(first.value));
            for p in points {
                let position = pos2(x(p.tick), y(p.value));
                painter.line_segment([previous, position], stroke);
                painter.circle_filled(position, 3.0, theme::CHALK);
                previous = position;
            }
            painter.line_segment([previous, pos2(rect.right(), previous.y)], stroke);
        }
        if let Some(tick) = playhead {
            painter.vline(x(tick), rect.y_range(), Stroke::new(1.0, theme::ASH));
        }
        if response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let closest = points
                .iter()
                .map(|p| (p, pos.distance_sq(pos2(x(p.tick), y(p.value)))))
                .filter(|(_, d)| *d <= 64.0)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((p, _)) = closest {
                self.selected = Some(p.tick);
                self.tick = p.tick;
                self.value = p.value;
            } else {
                self.selected = None;
                self.tick = axis.tick(rect, pos.x);
                let fraction = ((rect.bottom() - pos.y) / rect.height()).clamp(0.0, 1.0);
                self.value = info.map_or_else(
                    || min + f64::from(fraction) * (max - min),
                    |p| plain_value(p, fraction),
                );
            }
        }
        painter.circle_stroke(
            pos2(x(self.tick), y(self.value)),
            5.0,
            Stroke::new(1.5, theme::CHALK),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_onto_another_point_keeps_one_value_per_tick() {
        let a = AutoPoint {
            tick: 0,
            value: -12.0,
        };
        let b = AutoPoint {
            tick: 60,
            value: 3.0,
        };
        let c = AutoPoint {
            tick: 120,
            value: -6.0,
        };
        let moved = AutoPoint {
            tick: c.tick,
            value: 2.5,
        };
        assert_eq!(
            edit_points(&[a, b, c], Some(b.tick), Some(moved)),
            [a, moved]
        );
        assert_eq!(edit_points(&[a], Some(a.tick), None), []);
    }
}
