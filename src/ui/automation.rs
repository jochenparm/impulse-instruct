//! Automation target selection and point controls for the clip editor.
use std::sync::Arc;

use egui::{ComboBox, DragValue, Ui};
use km_ipc::wire::ParamInfo;

use super::instrument::plain_value;
use crate::conductor::Handle;
use crate::engine::params::Parameters;
use crate::model::{AutoPoint, Clip, ClipId, InsertId, ParamTarget, Track};
use crate::ui::next::kit;

#[derive(Default)]
pub(super) struct Lane {
    active: Option<(ClipId, ParamTarget)>,
    selected: Option<AutoPoint>,
    tick: u32,
    value: f64,
    filter: String,
}

pub(super) struct LaneControls<'a> {
    pub points: &'a [AutoPoint],
    pub edit: Option<Vec<AutoPoint>>,
    pub info: Option<ParamInfo>,
    pub picked: bool,
}

type Bank = (Option<InsertId>, Arc<Parameters>);

pub(super) fn lane_points(clip: &Clip, target: ParamTarget) -> &[AutoPoint] {
    clip.automation
        .iter()
        .find(|a| a.target == target)
        .map_or(&[], |lane| &lane.points)
}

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

pub(crate) fn edit_points(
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
    pub(super) fn controls<'a>(
        &mut self,
        ui: &mut Ui,
        track: &Track,
        clip: &'a Clip,
        handle: &Handle,
    ) -> Option<LaneControls<'a>> {
        let id = |suffix: &str| format!("clip.{}.automation.{suffix}", clip.id.0);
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
        let Some((target, mut picked)) = self.choose_target(ui, clip, &banks) else {
            self.active = None;
            ui.label("Load an instrument or insert with automatable parameters to start a lane.");
            return None;
        };
        let info = parameter(&banks, target);
        let points = lane_points(clip, target);
        let at = |tick| {
            points
                .binary_search_by_key(&tick, |p| p.tick)
                .ok()
                .map(|i| points[i])
        };
        if self.active != Some((clip.id, target)) {
            self.active = Some((clip.id, target));
            self.selected = points.first().copied();
            self.tick = self.selected_tick().unwrap_or(0);
            self.value = points
                .first()
                .map_or_else(|| info.map_or(0.0, |p| p.value), |p| p.value);
        } else if let Some(source) = self.selected {
            // A change elsewhere in the lane must leave this draft alone.
            match at(source.tick) {
                Some(updated) if updated != source => self.place(updated, true),
                None => self.selected = None,
                _ => {}
            }
        }
        let length = clip.len.max(1);
        self.tick = self.tick.min(length - 1);
        let mut edit = None;
        ui.horizontal_wrapped(|ui| {
            let selector = ComboBox::from_id_salt("automation_point")
                .selected_text(
                    self.selected_tick()
                        .map_or_else(|| "New point".into(), |t| format!("Point {t}")),
                )
                .show_ui(ui, |ui| {
                    let new = ui.selectable_label(self.selected.is_none(), "New point");
                    if kit::clicked_on(&new, target) {
                        self.selected = None;
                        picked = true;
                    }
                    super::probe::identify(&new, &id("point.new"));
                    for p in points {
                        let entry = ui.selectable_label(
                            self.selected == Some(*p),
                            format!("{} · {}", p.tick, p.value),
                        );
                        if kit::clicked_on(&entry, (target, *p)) {
                            if self.selected != Some(*p) {
                                self.place(*p, true);
                            }
                            picked = true;
                        }
                        super::probe::identify(&entry, &id(&format!("point.select.{}", p.tick)));
                    }
                });
            super::probe::identify(&selector.response, &id("point.select"));
            ui.label("Tick");
            let tick = ui
                .add(DragValue::new(&mut self.tick).range(0..=length - 1))
                .accessible_name("Tick");
            super::probe::identify(&tick, &id("point.tick"));
            ui.label("Value");
            let mut field = DragValue::new(&mut self.value).speed(0.01);
            if let Some(p) = info {
                field = field.range(p.min..=p.max).speed((p.max - p.min) / 200.0);
                if !p.unit.is_empty() {
                    field = field.suffix(format!(" {}", p.unit));
                }
            }
            let value = ui.add(field).accessible_name("Value");
            super::probe::identify(&value, &id("point.value"));
            let apply = ui.button("Apply point");
            super::probe::identify(&apply, &id("point.apply"));
            let add = kit::clicked_on(&apply, (target, self.selected, clip.len, at(self.tick)));
            let remove = ui.add_enabled(self.selected.is_some(), egui::Button::new("Remove point"));
            super::probe::identify(&remove, &id("point.remove"));
            let delete = kit::clicked_on(&remove, (target, self.selected));
            if add || delete {
                picked = true;
                if let Some(p) = info
                    && p.steps > 0
                {
                    self.value = plain_value(p, ((self.value - p.min) / (p.max - p.min)) as f32);
                }
                let new = add.then_some(AutoPoint {
                    tick: self.tick,
                    value: self.value,
                });
                let edited = edit_points(points, self.selected_tick(), new);
                edit = (edited != points).then_some(edited);
                self.selected = new;
            }
        });
        Some(LaneControls {
            points,
            edit,
            info: info.cloned(),
            picked,
        })
    }

    fn choose_target(
        &mut self,
        ui: &mut Ui,
        clip: &Clip,
        banks: &[Bank],
    ) -> Option<(ParamTarget, bool)> {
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
        let mut picked = false;
        let selector = ComboBox::from_id_salt(("automation_parameter", clip.id))
            .width(ui.available_width())
            .truncate()
            .selected_text(label(choice, parameter(banks, choice)))
            .show_ui(ui, |ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.filter).hint_text("Find a parameter"),
                );
                super::probe::identify(&field, "automation.parameter.search");
                let filter = self.filter.to_lowercase();
                let entry_id = |target: ParamTarget| {
                    let slot = target
                        .insert
                        .map_or_else(|| "instrument".to_owned(), |id| format!("insert.{}", id.0));
                    format!("clip.{}.automation.target.{slot}.{}", clip.id.0, target.id)
                };
                for a in &clip.automation {
                    let name = label(a.target, parameter(banks, a.target));
                    if name.to_lowercase().contains(&filter) {
                        let entry =
                            ui.selectable_value(&mut choice, a.target, format!("{name} (lane)"));
                        picked |= entry.clicked();
                        super::probe::identify(&entry, &entry_id(a.target));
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
                            let entry = ui.selectable_value(&mut choice, target, name);
                            picked |= entry.clicked();
                            super::probe::identify(&entry, &entry_id(target));
                        }
                    }
                }
            });
        super::probe::identify(
            &selector.response,
            &format!("clip.{}.automation.target", clip.id.0),
        );
        Some((choice, picked))
    }

    pub(super) fn selected_tick(&self) -> Option<u32> {
        self.selected.map(|p| p.tick)
    }

    pub(super) fn target(&self) -> Option<ParamTarget> {
        self.active.map(|(_, target)| target)
    }

    pub(super) fn draft(&self) -> AutoPoint {
        AutoPoint {
            tick: self.tick,
            value: self.value,
        }
    }

    pub(super) fn place(&mut self, point: AutoPoint, existing: bool) {
        self.tick = point.tick;
        self.value = point.value;
        self.selected = existing.then_some(point);
    }
}
