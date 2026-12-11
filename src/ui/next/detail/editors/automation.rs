use super::{ClipView, Viewport, control, time::marked, tokens};
use crate::{
    model::{AutoPoint, PPQ},
    ui::{automation::Lane, instrument::plain_value},
};
use egui::{Pos2, Rect, Sense, Stroke, Ui, pos2};

#[derive(Default)]
pub(super) struct Automation {
    lane: Lane,
}
impl Automation {
    pub fn show(&mut self, ui: &mut Ui, ctx: &ClipView<'_>, view: &mut Viewport, zoom: &mut f32) {
        let Some((points, info)) = self.lane.controls(ui, ctx.track, ctx.clip, ctx.handle) else {
            return;
        };
        let info = info.as_ref();
        let size = ui.available_size();
        let (outer, response) = ui.allocate_exact_size(size, Sense::click());
        let area = outer.shrink(tokens::SPACE_XS);
        if !area.is_positive() {
            return;
        }
        let axis = view.navigate(&response, area, ctx, zoom, false);
        control(
            response.clone(),
            &ctx.id("automation.graph"),
            "Automation value lane",
        )
        .on_hover_text("Click to place or select a point, then apply.");
        let (min, max) = info.map_or_else(
            || {
                points.iter().fold((0.0_f64, 1.0_f64), |(lo, hi), p| {
                    (lo.min(p.value), hi.max(p.value))
                })
            },
            |p| (p.min, p.max),
        );
        let position = |p: AutoPoint| {
            pos2(
                axis.x(area, p.tick),
                area.bottom()
                    - ((p.value - min) / (max - min).max(f64::EPSILON)).clamp(0.0, 1.0) as f32
                        * area.height(),
            )
        };
        ctx.grid_lines(ui, area, axis, PPQ);
        let painter = ui.painter_at(area);
        let draw = |points: &[AutoPoint], ink| {
            if let Some(first) = points.first() {
                let mut prev = pos2(axis.x(area, 0), position(*first).y);
                for p in points {
                    let pos = position(*p);
                    painter.line_segment([prev, pos], Stroke::new(tokens::STROKE_WIDTH, ink));
                    prev = pos;
                }
                painter.line_segment(
                    [prev, pos2(axis.x(area, ctx.clip.len), prev.y)],
                    Stroke::new(tokens::STROKE_WIDTH, ink),
                );
            }
        };
        draw(points, ctx.color);
        if let Some(target) = self.lane.target()
            && let Some(lane) = ctx
                .upcoming
                .and_then(|clip| clip.automation.iter().find(|l| l.target == target))
            && points != lane.points
        {
            draw(&lane.points, tokens::AGENT);
        }
        let draft = self.lane.draft();
        for p in points {
            let at = position(*p);
            if !area.contains(at) {
                continue;
            }
            painter.circle_filled(at, tokens::SPACE_XS, ctx.color);
            marked(
                ui,
                ("automation.point", p.tick),
                format_args!("clip.{}.automation.point.{}", ctx.clip.id.0, p.tick),
                || format!("Point at {}", p.tick),
                Rect::from_center_size(at, egui::Vec2::splat(tokens::SPACE_MD)),
                Some(draft == *p),
            );
        }
        if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            let near = points
                .iter()
                .map(|p| (*p, position(*p).distance(at)))
                .filter(|(_, distance)| *distance <= tokens::SPACE_SM)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((p, _)) = near {
                self.lane.place(p, true);
            } else {
                let fraction = ((area.bottom() - at.y) / area.height()).clamp(0.0, 1.0);
                let value = info.map_or_else(
                    || min + f64::from(fraction) * (max - min),
                    |p| plain_value(p, fraction),
                );
                self.lane.place(
                    AutoPoint {
                        tick: axis.tick(area, at.x, ctx.clip.len),
                        value,
                    },
                    false,
                );
            }
        }
        let selected: Pos2 = position(self.lane.draft());
        painter.circle_stroke(
            selected,
            tokens::SPACE_SM,
            Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
        );
        ctx.playhead(ui, area, axis);
    }
}
