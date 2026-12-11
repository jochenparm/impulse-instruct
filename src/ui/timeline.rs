use egui::{Align2, DragValue, FontId, Rect, ScrollArea, Sense, Stroke, Ui, pos2, vec2};

use super::theme;
use crate::command::{At, Author, Command, Transaction};
use crate::conductor::{Handle, View};
use crate::model::{ClipId, LoopRegion, Placement, TrackId};

pub(super) struct TimeAxis {
    pub(super) first: u64,
    pub(super) span: u64,
}

impl TimeAxis {
    pub(super) fn x(&self, rect: Rect, tick: u64) -> f32 {
        rect.left() + ((tick as f64 - self.first as f64) / self.span as f64) as f32 * rect.width()
    }

    pub(super) fn tick(&self, rect: Rect, x: f32) -> u32 {
        let fraction = ((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let offset = ((f64::from(fraction) * self.span as f64) as u64).min(self.span - 1);
        (self.first + offset).min(u64::from(u32::MAX)) as u32
    }
}

pub(super) struct Timeline {
    first_bar: u32,
    bars: u32,
    cursor: u32,
    len: u32,
    loop_start: u32,
    loop_end: u32,
    selected: Option<(TrackId, u32)>,
    files: super::midi_file::Files,
    export: super::bounce::Export,
    section_bars: u16,
    tempo_bar: u32,
    tempo_bpm: f64,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            first_bar: 1,
            bars: 8,
            cursor: 0,
            len: crate::model::PPQ * 4,
            loop_start: 0,
            loop_end: crate::model::PPQ * 4,
            selected: None,
            files: Default::default(),
            export: Default::default(),
            section_bars: 1,
            tempo_bar: 2,
            tempo_bpm: 120.0,
        }
    }
}

impl Timeline {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        view: &std::sync::Arc<View>,
        clip: Option<ClipId>,
        handle: &Handle,
        engine: &crate::api::EngineApi,
    ) {
        let project = &view.session.project;
        let bar = project.tempo.bar_ticks();
        let cursor = view.timeline_position(handle.clock().1.max(0.0) as u64);
        self.files.show(ui, handle, view);
        self.export.show(ui, &view.session, engine);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Play timeline").clicked() {
                handle.user("Play timeline", Command::PlayTimeline);
            }
            ui.label("First bar");
            ui.add(DragValue::new(&mut self.first_bar).range(1..=(u32::MAX / bar).max(1)));
            ui.label("Bars shown");
            ui.add(DragValue::new(&mut self.bars).range(1..=64));
            ui.menu_button("Append section", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Bars");
                    ui.add(DragValue::new(&mut self.section_bars).range(1..=u16::MAX));
                });
                for scene in &project.scenes {
                    if ui.button(&scene.name).clicked() {
                        handle.user(
                            "Append section",
                            Command::AppendSection {
                                scene: scene.id,
                                bars: self.section_bars,
                            },
                        );
                        ui.close();
                    }
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            if let Some(region) = project.loop_region {
                ui.label(format!("Loop {}–{}", region.start, region.end));
                if ui.button("Clear loop").clicked() {
                    handle.user("Clear loop", Command::SetLoopRegion { region: None });
                }
            }
            ui.label("From tick");
            ui.add(DragValue::new(&mut self.loop_start));
            ui.label("To");
            ui.add(DragValue::new(&mut self.loop_end));
            if ui
                .add_enabled(
                    self.loop_end > self.loop_start,
                    egui::Button::new("Set loop"),
                )
                .clicked()
            {
                handle.user(
                    "Set loop",
                    Command::SetLoopRegion {
                        region: Some(LoopRegion {
                            start: self.loop_start,
                            end: self.loop_end,
                        }),
                    },
                );
            }
        });
        // Where the song changes tempo.
        ui.horizontal_wrapped(|ui| {
            ui.label("Tempo from bar");
            ui.add(DragValue::new(&mut self.tempo_bar).range(2..=(u32::MAX / bar).max(2)));
            ui.add(
                DragValue::new(&mut self.tempo_bpm)
                    .range(20.0..=400.0)
                    .speed(0.25)
                    .fixed_decimals(1)
                    .suffix(" BPM"),
            );
            if ui.button("Change tempo there").clicked() {
                handle.user(
                    "Set tempo change",
                    Command::SetTempoChange {
                        tick: (self.tempo_bar - 1).saturating_mul(bar),
                        bpm: Some(self.tempo_bpm),
                    },
                );
            }
            for change in &project.tempo_changes {
                let at = match change.tick % bar {
                    0 => format!("bar {}", change.tick / bar + 1),
                    _ => format!("tick {}", change.tick),
                };
                ui.label(format!("{at}: {:.1} BPM", change.bpm));
                if ui
                    .small_button("×")
                    .on_hover_text("Remove this tempo change")
                    .clicked()
                {
                    handle.user(
                        "Remove tempo change",
                        Command::SetTempoChange {
                            tick: change.tick,
                            bpm: None,
                        },
                    );
                }
            }
        });
        let selected = self.selected.and_then(|(id, start)| {
            let track = project.track(id)?;
            Some((id, *track.timeline.iter().find(|p| p.start == start)?))
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Start tick");
            ui.add(DragValue::new(&mut self.cursor));
            ui.label("Length");
            ui.add(DragValue::new(&mut self.len).range(1..=u32::MAX));
            if let Some(id) = clip
                && ui.button("Place selected clip").clicked()
            {
                handle.user(
                    "Place clip",
                    Command::PlaceClip {
                        clip: id,
                        start: self.cursor,
                        len: self.len,
                    },
                );
            }
            if let Some((id, p)) = selected {
                if ui.button("Move / resize").clicked() {
                    handle.submit(Transaction {
                        author: Author::User,
                        label: "Edit placement".into(),
                        at: At::Now,
                        cmds: vec![
                            Command::RemovePlacement {
                                track: id,
                                start: p.start,
                            },
                            Command::PlaceClip {
                                clip: p.clip,
                                start: self.cursor,
                                len: self.len,
                            },
                        ],
                    });
                    self.selected = Some((id, self.cursor));
                }
                if ui.button("Remove").clicked() {
                    handle.user(
                        "Remove placement",
                        Command::RemovePlacement {
                            track: id,
                            start: p.start,
                        },
                    );
                }
            }
        });
        let first = u64::from(self.first_bar - 1) * u64::from(bar);
        let span = u64::from(self.bars) * u64::from(bar);
        let last = first + span;
        let axis = TimeAxis { first, span };
        ScrollArea::vertical()
            .id_salt("timeline_lanes")
            .show(ui, |ui| {
                for track in &project.tracks {
                    ui.horizontal(|ui| {
                        ui.label(&track.name);
                        if view
                            .session
                            .perf
                            .song
                            .as_ref()
                            .is_some_and(|s| s.timeline && s.overrides.contains(&track.id))
                            && ui.small_button("Back to timeline").clicked()
                        {
                            handle.user(
                                "Back to timeline",
                                Command::BackToTimeline { track: track.id },
                            );
                        }
                    });
                    let (rect, response) = ui.allocate_exact_size(
                        vec2(ui.available_width().max(1.0), 30.0),
                        Sense::click(),
                    );
                    let painter = ui.painter_at(rect);
                    let x = |tick| axis.x(rect, tick);
                    painter.rect_filled(rect, 2, theme::VOID);
                    for i in 0..self.bars {
                        let at = x(first + u64::from(i) * u64::from(bar));
                        painter.vline(at, rect.y_range(), Stroke::new(1.0, theme::ASH));
                    }
                    for p in &track.timeline {
                        if u64::from(p.end()) <= first || u64::from(p.start) >= last {
                            continue;
                        }
                        let r = Rect::from_min_max(
                            pos2(x(u64::from(p.start).max(first)), rect.top() + 2.0),
                            pos2(x(u64::from(p.end()).min(last)), rect.bottom() - 2.0),
                        );
                        super::probe::mark(
                            ui,
                            (track.id, p.start),
                            format_args!("Clip {} at {}", p.clip.0, p.start),
                            r,
                        );
                        let chosen = self.selected == Some((track.id, p.start));
                        painter.rect_filled(r, 2, if chosen { theme::HAZE } else { theme::SMOKE });
                        if let Some(c) = track.clips.iter().find(|c| c.id == p.clip) {
                            painter.with_clip_rect(r).text(
                                r.left_center() + vec2(4.0, 0.0),
                                Align2::LEFT_CENTER,
                                &c.name,
                                FontId::proportional(13.0),
                                theme::VOID,
                            );
                        }
                    }
                    if let Some(tick) = cursor.filter(|t| (first..last).contains(t)) {
                        painter.vline(x(tick), rect.y_range(), Stroke::new(2.0, theme::CURSOR));
                    }
                    if response.clicked()
                        && let Some(pos) = response.interact_pointer_pos()
                    {
                        let tick = axis.tick(rect, pos.x);
                        if let Some(Placement { start, len, .. }) = track
                            .timeline
                            .iter()
                            .find(|p| p.start <= tick && tick < p.end())
                        {
                            self.selected = Some((track.id, *start));
                            self.cursor = *start;
                            self.len = *len;
                        } else {
                            self.selected = None;
                            self.cursor = tick / bar * bar;
                        }
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_axis_respects_scroll_zoom_and_half_open_edges() {
        let rect = Rect::from_min_size(pos2(40.0, 0.0), vec2(256.0, 30.0));
        for (first, span) in [(0, 3840), (12_000, 960), (8_000_000, 30_720)] {
            let axis = TimeAxis { first, span };
            for tick in [first, first + span / 4, first + span / 2] {
                assert_eq!(axis.tick(rect, axis.x(rect, tick)), tick as u32);
            }
            assert_eq!(axis.tick(rect, rect.left() - 1.0), first as u32);
            assert_eq!(axis.tick(rect, rect.right()), (first + span - 1) as u32);
        }
    }
}
