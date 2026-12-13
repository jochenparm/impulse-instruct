//! A minute of engine readings, sampled while any view is open.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use egui::{Align2, FontId, Sense, Stroke, Ui, pos2, vec2};

use crate::{
    api::EngineApi,
    engine::{meter::EngineLine, supervisor::SlotState},
    ui::next::{
        kit::{self, icon::Icon},
        tokens,
    },
};

#[derive(Default)]
pub(in crate::ui::next::studio) struct History {
    samples: VecDeque<(Instant, f32)>,
    cleared: EngineLine,
}

const MINUTE: Duration = Duration::from_secs(60);

impl History {
    pub(in crate::ui::next::studio) fn sample(&mut self, now: Instant, load: f32) {
        while self
            .samples
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > MINUTE)
        {
            self.samples.pop_front();
        }
        if self
            .samples
            .back()
            .is_none_or(|(t, _)| now.duration_since(*t) >= Duration::from_millis(500))
        {
            self.samples.push_back((now, load));
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, engine: &EngineApi) {
        let line = engine.stats.as_ref().map(|s| s.line()).unwrap_or_default();
        ui.horizontal(|ui| {
            ui.heading("Engine");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::icon_action(
                    ui,
                    "studio.audio.reset",
                    "Clear load history and counters",
                    Icon::Refresh,
                )
                .clicked()
                {
                    self.samples.clear();
                    self.cleared = line;
                }
            });
        });
        self.plot(ui);
        let Some(supervisor) = &engine.supervisor else {
            ui.label("Audio is off");
            return;
        };
        let slots = supervisor.status();
        let running = slots.iter().filter(|s| s.state == SlotState::Running);
        let rt = running.clone().filter(|s| s.realtime).count();
        let priority = match line.realtime {
            true => "Callback",
            false => "Normal callback",
        };
        for (name, value) in [
            (
                "Late blocks",
                line.late_blocks
                    .saturating_sub(self.cleared.late_blocks)
                    .to_string(),
            ),
            ("Limiter", format!("{:.1} dB", line.limiter_db)),
            (
                "Real-time priority",
                format!("{priority} · {rt}/{} helpers", running.count()),
            ),
            (
                "Stream errors",
                line.device_errors
                    .saturating_sub(self.cleared.device_errors)
                    .to_string(),
            ),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.label(name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.monospace(value);
                });
            });
            ui.separator();
        }
    }

    fn plot(&self, ui: &mut Ui) {
        let (area, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), tokens::LOAD_PLOT_HEIGHT),
            Sense::hover(),
        );
        let peak = self.samples.iter().map(|(_, v)| *v).fold(0.0, f32::max);
        let caption = format!("Peak {:.0}% · last minute", peak * 100.0);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &caption));
        crate::ui::probe::identify(&response, "studio.audio.load");
        let p = ui.painter();
        p.rect_filled(area, tokens::RADIUS_INNER, tokens::GROUND);
        let area = area.shrink(tokens::SPACE_SM);
        p.text(
            area.left_top(),
            Align2::LEFT_TOP,
            caption,
            FontId::monospace(tokens::CAPTION),
            tokens::TEXT_MUTED,
        );
        let now = Instant::now();
        let y =
            |v: f32| area.bottom() - v / peak.max(1.0) * (area.height() - tokens::CAPTION * 1.5);
        let at = y(peak);
        p.hline(
            area.x_range(),
            at,
            Stroke::new(tokens::STROKE_WIDTH * 0.5, tokens::CONTROL),
        );
        let points = self.samples.iter().map(|(time, load)| {
            let age = now.duration_since(*time).as_secs_f32() / 60.0;
            pos2(area.right() - area.width() * age.min(1.0), y(*load))
        });
        p.add(egui::Shape::line(
            points.collect(),
            Stroke::new(tokens::STROKE_WIDTH, tokens::METER_SAFE),
        ));
    }
}

#[test]
fn the_load_history_is_bounded_by_elapsed_time() {
    let mut history = History::default();
    let start = Instant::now();
    for ms in 0..=60000 {
        history.sample(start + Duration::from_millis(ms), ms as f32);
    }
    assert_eq!(history.samples.len(), 121);
    history.sample(start + Duration::from_secs(121), 0.2);
    assert_eq!(history.samples.len(), 1);
    assert_eq!(history.samples[0].1, 0.2);
}
