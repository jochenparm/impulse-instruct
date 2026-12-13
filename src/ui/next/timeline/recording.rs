//! The loop brace can punch without looping. Each completed turn plays on the next.
use super::*;
use crate::{midi::record::DraftNote, model::TimelineRecord};
use kit::icon::Icon;

impl Timeline {
    pub(in crate::ui::next) fn record_options(&self, view: &View) -> TimelineRecord {
        let region = view.session.project.loop_region.is_some();
        let perf = &view.session.perf;
        let (punch_in, punch_out) = if let Some(pass) = &perf.timeline_pass {
            (pass.punch_in, pass.punch_out)
        } else if let Some(arm) = perf.automation_arm {
            (arm.punch_in, arm.punch_out)
        } else {
            (self.punch_in, self.punch_out)
        };
        TimelineRecord {
            cursor: self.cursor,
            punch_in: region && punch_in,
            punch_out: region && punch_out,
        }
    }

    pub(super) fn punch_controls(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        view: &View,
        project: &Project,
    ) {
        let region = project.loop_region;
        let disabled = project.loop_disabled;
        let perf = &view.session.perf;
        if region.is_none() {
            self.punch_in = false;
            self.punch_out = false;
        }
        let options = self.record_options(view);
        let target = (view.epoch(), region, disabled);
        ui.add_enabled_ui(region.is_some() && !perf.recording(), |ui| {
            let looped = kit::icon_button(
                ui,
                "timeline.loop.enabled",
                "Loop",
                Icon::Loop,
                region.is_some() && !disabled,
            );
            if kit::clicked_on(&looped, target) {
                let tx = Transaction {
                    author: Author::User,
                    at: At::Now,
                    label: "Loop".into(),
                    cmds: vec![Command::SetLoopEnabled { enabled: disabled }],
                };
                self.changes.push(handle.submit_checked(
                    view.epoch(),
                    tx,
                    "The loop changed",
                    move |p| p.loop_region == region && p.loop_disabled == disabled,
                ));
            }
            for (id, name, icon, flag, active, punch_in, punch_out) in [
                (
                    "timeline.punch.in",
                    "Punch in",
                    Icon::PunchIn,
                    &mut self.punch_in,
                    options.punch_in,
                    !options.punch_in,
                    options.punch_out,
                ),
                (
                    "timeline.punch.out",
                    "Punch out",
                    Icon::PunchOut,
                    &mut self.punch_out,
                    options.punch_out,
                    options.punch_in,
                    !options.punch_out,
                ),
            ] {
                let button = kit::icon_button(ui, id, name, icon, active);
                if kit::clicked_on(&button, (target, active, perf.automation_arm)) {
                    *flag = !active;
                    if perf.automation_arm.is_some() {
                        let tx = Transaction {
                            author: Author::User,
                            at: At::Now,
                            label: name.into(),
                            cmds: vec![Command::ArmAutomation {
                                armed: true,
                                punch_in,
                                punch_out,
                            }],
                        };
                        let current = handle.clone();
                        let arm = perf.automation_arm;
                        self.changes.push(handle.submit_checked(
                            view.epoch(),
                            tx,
                            "The automation arm or loop changed",
                            move |p| {
                                p.loop_region == region
                                    && current.view().session.perf.automation_arm == arm
                            },
                        ));
                    }
                }
            }
        })
        .response
        .on_disabled_hover_text(if region.is_none() {
            "Draw a loop brace above the ruler first"
        } else {
            "Finish recording to adjust the range"
        });
    }
}

impl LaneFrame<'_> {
    pub(super) fn recording_lanes(
        &self,
        ui: &mut Ui,
        axis: Axis,
        labels: f32,
        track: &Track,
        tick: f64,
    ) -> bool {
        let Some(pass) = &self.view.session.perf.timeline_pass else {
            return false;
        };
        if !pass.tracks.contains_key(&track.id) {
            return false;
        }
        let shared = self.handle.shared();
        let now = (tick as u64).max(pass.start);
        let counting = shared
            .metronome
            .progress(std::time::Instant::now())
            .is_some();
        let waiting = now < pass.tick(pass.first());
        let cycle = pass.cycle(now);
        let (start, length) = match (pass.region, cycle) {
            (Some(r), Some(_)) => (r.start, u64::from(r.end - r.start)),
            _ => (pass.first(), now.saturating_sub(pass.tick(pass.first()))),
        };
        let current = cycle.unwrap_or_default();
        let draft = shared.recording.timeline(pass);
        let notes = draft
            .as_ref()
            .and_then(|d| d.notes.get(&track.id))
            .map_or(&[][..], Vec::as_slice);
        let color = TRACKS[usize::from(track.color)].1;
        let mut bottom = axis.rect.bottom();
        // Keep the latest three turns visible while recording. Stop reveals all takes.
        for n in (current.saturating_sub(2)..=current).rev() {
            let live = n == current;
            let name = if counting {
                "Count-in".into()
            } else if waiting {
                "Waiting for punch".into()
            } else if live {
                format!("Take {} · Recording", n + 1)
            } else {
                format!("Take {}", n + 1)
            };
            let (head, lane) = row(ui, labels, "", BUTTON_HEIGHT + SPACE_LG);
            bottom = lane.bottom();
            label(
                ui.painter(),
                head,
                &name,
                if live { METER_CLIP } else { TEXT_MUTED },
            );
            marker(
                ui,
                &format!("timeline.record.{}.{}", track.id.0, n + 1),
                &name,
                head,
            );
            if counting || waiting {
                continue;
            }
            let origin = pass.tick(start) + n * length;
            let end = now.min(origin + length);
            let block = Strip {
                start,
                origin,
                end,
                notes,
                peaks: draft
                    .as_ref()
                    .and_then(|d| d.peaks.get(&track.id))
                    .map_or(&[][..], Vec::as_slice),
            };
            let tint = if live { METER_CLIP } else { color };
            block.paint(ui, axis, lane, tint);
            if live {
                block.paint(ui, axis, axis.rect, tint);
            }
        }
        if !counting && let Some(at) = self.view.timeline_position(now) {
            let rect = axis.rect.with_max_y(bottom);
            ui.painter_at(rect).vline(
                axis.x(at as f64),
                rect.y_range(),
                Stroke::new(STROKE_WIDTH, METER_CLIP),
            );
        }
        true
    }
}

struct Strip<'a> {
    start: u32,
    origin: u64,
    end: u64,
    notes: &'a [DraftNote],
    peaks: &'a [crate::midi::record::Peak],
}

impl Strip<'_> {
    fn paint(&self, ui: &Ui, axis: Axis, lane: Rect, color: egui::Color32) {
        let at = |time: u64| f64::from(self.start) + time.saturating_sub(self.origin) as f64;
        let Some(rect) = interval(axis, lane, f64::from(self.start), at(self.end)) else {
            return;
        };
        let paint = ui.painter_at(rect);
        paint.rect_filled(rect, RADIUS_SMALL, PANEL);
        paint.rect_filled(rect, RADIUS_SMALL, color.gamma_multiply(0.25));
        paint.rect_stroke(
            rect,
            RADIUS_SMALL,
            Stroke::new(STROKE_WIDTH, color),
            StrokeKind::Inside,
        );
        for peak in self.peaks {
            if peak.at < self.origin || peak.at > self.end {
                continue;
            }
            let radius = (peak.level.min(1.) * rect.height() * 0.45).max(HAIRLINE);
            let center = rect.center().y;
            paint.vline(
                axis.x(at(peak.at)),
                (center - radius)..=(center + radius),
                Stroke::new(STROKE_WIDTH, color),
            );
        }
        let (low, high) = self
            .notes
            .iter()
            .fold((127, 0), |(low, high), n| (low.min(n.key), high.max(n.key)));
        let (low, high) = (low.saturating_sub(2), high.saturating_add(2));
        for note in self.notes {
            let end = note.end.unwrap_or(self.end).min(self.end);
            if end <= self.origin || note.start >= end {
                continue;
            }
            let y = egui::remap_clamp(
                f32::from(note.key),
                f32::from(low)..=f32::from(high),
                (rect.bottom() - SPACE_XS)..=(rect.top() + SPACE_XS),
            );
            let x = axis.x(at(note.start));
            paint.hline(
                x..=axis.x(at(end)).max(x + STROKE_WIDTH),
                y,
                Stroke::new(STROKE_WIDTH, color),
            );
        }
    }
}
