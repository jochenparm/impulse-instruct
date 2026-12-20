use super::{ClipView, Command, Viewport, control, time::marked, tokens};
use crate::{
    model::{AutoPoint, Clip, ParamTarget},
    ui::{
        automation::{Lane, lane_points},
        instrument::plain_value,
    },
};
use egui::{Pos2, Rect, Sense, Stroke, Ui, pos2};

#[derive(Debug, PartialEq)]
enum Preview<'a> {
    Unchanged,
    Points(&'a [AutoPoint]),
    Removed,
}

fn preview<'a>(
    upcoming: Option<&'a Clip>,
    target: Option<ParamTarget>,
    points: &[AutoPoint],
) -> Preview<'a> {
    let (Some(clip), Some(target)) = (upcoming, target) else {
        return Preview::Unchanged;
    };
    match clip.automation.iter().find(|lane| lane.target == target) {
        Some(lane) if lane.points != points => Preview::Points(&lane.points),
        None if !points.is_empty() => Preview::Removed,
        _ => Preview::Unchanged,
    }
}
fn fallback_range(points: &[AutoPoint], preview: &Preview<'_>) -> (f64, f64) {
    let prepared = match preview {
        Preview::Points(p) => *p,
        _ => &[],
    };
    points
        .iter()
        .chain(prepared)
        .fold((0.0_f64, 1.0_f64), |(lo, hi), p| {
            (lo.min(p.value), hi.max(p.value))
        })
}

fn visible_points(
    points: &[AutoPoint],
    area: Rect,
    position: impl Fn(AutoPoint) -> Pos2,
) -> impl Iterator<Item = (AutoPoint, Pos2)> {
    points
        .iter()
        .map(move |&p| (p, position(p)))
        .filter(move |(_, pos)| area.contains(*pos))
}

fn hit(
    points: &[AutoPoint],
    area: Rect,
    position: impl Fn(AutoPoint) -> Pos2,
    at: Pos2,
) -> Option<AutoPoint> {
    visible_points(points, area, position)
        .map(|(p, pos)| (p, pos.distance(at)))
        .filter(|(_, distance)| *distance <= tokens::SPACE_SM)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p)
}

#[derive(Default)]
pub(super) struct Automation {
    lane: Lane,
    pub select_on_open: bool,
    band: Option<crate::ui::next::selection::band::Band>,
}
impl Automation {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        ctx: &ClipView<'_>,
        view: &mut Viewport,
        zoom: &mut f32,
        selection: &mut super::EditSelection,
    ) {
        let opened = std::mem::take(&mut self.select_on_open);
        selection.retain_clip_items(ctx.clip);
        let previous = self.lane.target();
        let Some(controls) = self.lane.controls(ui, ctx.track, ctx.clip, ctx.handle) else {
            return;
        };
        let points = controls.points;
        let info = controls.info;
        let target = self
            .lane
            .target()
            .expect("controls return a lane with a target");
        if let Some(edited) = controls.edit {
            // SetAutomation replaces the whole lane, including any intervening edits.
            let before = points.to_vec();
            let len = ctx.clip.len;
            ctx.submit(
                "Edit automation point",
                Command::SetAutomation {
                    allow_tail: true,
                    clip: ctx.clip.id,
                    target,
                    points: edited,
                },
                move |_, clip| clip.len == len && lane_points(clip, target) == before,
            );
        }
        let tick = self.lane.selected_tick();
        let pick = |s: &mut super::EditSelection| {
            s.points(
                ctx.track.id,
                ctx.clip.id,
                target,
                self.lane.draft().tick,
                tick.into_iter().collect(),
            );
        };
        if opened || controls.picked {
            pick(selection);
        } else if previous != Some(target)
            && matches!(&selection.items, crate::ui::next::selection::Items::Points { clip, target: lane, .. } if *clip == ctx.clip.id && Some(*lane) == previous)
        {
            selection.reconcile(pick);
        }
        let mut selected = selection.point_ticks(ctx.clip.id, target);
        // Show the point loaded in the inspector until the user takes a canvas selection.
        if !matches!(
            selection.cursor,
            Some(crate::ui::next::selection::Cursor::Lane(..))
        ) {
            selected.extend(tick);
        }
        let info = info.as_ref();
        let preview = preview(ctx.upcoming, self.lane.target(), points);
        if matches!(preview, Preview::Removed) {
            let removal = ui.colored_label(
                if ctx.agent_preview {
                    tokens::AGENT_TEXT
                } else {
                    tokens::TEXT
                },
                "Prepared change removes this lane",
            );
            crate::ui::probe::identify(&removal, &ctx.id("automation.preview.remove"));
        }
        view.ruler(ui, ctx, zoom, tokens::SPACE_XS, tokens::SPACE_XS);
        let size = ui.available_size();
        let (outer, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let area = outer.shrink(tokens::SPACE_XS);
        if !area.is_positive() {
            return;
        }
        let axis = view.navigate(&response, area, ctx, zoom, false, None);
        control(
            response.clone(),
            &ctx.id("automation.graph"),
            "Automation value lane",
        )
        .on_hover_text("Click to place or select a point, then apply.");
        let (min, max) = info.map_or_else(|| fallback_range(points, &preview), |p| (p.min, p.max));
        let position = |p: AutoPoint| {
            pos2(
                axis.x(p.tick),
                area.bottom()
                    - ((p.value - min) / (max - min).max(f64::EPSILON)).clamp(0.0, 1.0) as f32
                        * area.height(),
            )
        };
        ctx.grid_lines(ui, area, axis, None);
        let painter = ui.painter_at(area);
        let draw = |points: &[AutoPoint], ink| {
            if let Some(first) = points.first() {
                let mut prev = pos2(axis.x(0), position(*first).y);
                for p in points {
                    let pos = position(*p);
                    painter.line_segment([prev, pos], Stroke::new(tokens::STROKE_WIDTH, ink));
                    prev = pos;
                }
                painter.line_segment(
                    [prev, pos2(axis.x(ctx.clip.len), prev.y)],
                    Stroke::new(tokens::STROKE_WIDTH, ink),
                );
            }
        };
        draw(points, ctx.color);
        if let Preview::Points(prepared) = preview {
            draw(prepared, ctx.preview_color());
        }
        for (p, at) in visible_points(points, area, position) {
            let selected = selected.contains(&p.tick);
            painter.circle_filled(at, tokens::SPACE_XS, ctx.color);
            if selected {
                painter.circle_stroke(
                    at,
                    tokens::SPACE_SM,
                    Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
                );
            }
            marked(
                ui,
                ("automation.point", p.tick),
                format_args!("clip.{}.automation.point.{}", ctx.clip.id.0, p.tick),
                || format!("Point at {}", p.tick),
                Rect::from_center_size(at, egui::Vec2::splat(tokens::SPACE_MD)),
                Some(selected),
            );
        }
        if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            if let Some(p) = hit(points, area, position, at) {
                if ui.input(|i| i.modifiers.shift) {
                    if !selected.remove(&p.tick) {
                        selected.insert(p.tick);
                    }
                } else {
                    selected = std::collections::BTreeSet::from([p.tick]);
                }
                selection.points(ctx.track.id, ctx.clip.id, target, p.tick, selected.clone());
                self.lane.place(p, true);
            } else {
                selection.points(
                    ctx.track.id,
                    ctx.clip.id,
                    target,
                    axis.tick(at.x, ctx.clip.len),
                    Default::default(),
                );
                let fraction = ((area.bottom() - at.y) / area.height()).clamp(0.0, 1.0);
                let value = info.map_or_else(
                    || min + f64::from(fraction) * (max - min),
                    |p| plain_value(p, fraction),
                );
                self.lane.place(
                    AutoPoint {
                        tick: axis.tick(at.x, ctx.clip.len),
                        value,
                    },
                    false,
                );
            }
        }
        use crate::ui::next::selection::band::Band;
        if let Some(band) = Band::start(&response, area.min) {
            self.band = Some(band);
        }
        if let Some(band) = self.band
            && let Some((bounds, released)) = band.bounds(ui, area.min, area)
        {
            Band::paint(ui, bounds);
            if released {
                if !band.extend {
                    selected.clear();
                }
                selected.extend(visible_points(points, bounds, position).map(|(p, _)| p.tick));
                selection.points(
                    ctx.track.id,
                    ctx.clip.id,
                    target,
                    axis.tick(bounds.left(), ctx.clip.len),
                    selected,
                );
                self.band = None;
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.band = None;
        }
        let draft = self.lane.draft();
        if self
            .lane
            .selected_tick()
            .and_then(|tick| points.iter().find(|p| p.tick == tick))
            != Some(&draft)
        {
            let at: Pos2 = position(draft);
            painter.circle_stroke(
                at,
                tokens::SPACE_XS,
                Stroke::new(tokens::HAIRLINE, tokens::TEXT_MUTED),
            );
        }
        ctx.playhead(ui, area, axis);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{self, ClipId};

    #[test]
    fn only_painted_automation_points_are_selectable_at_the_edges() {
        let points = [119, 120, 600, 601].map(|tick| AutoPoint { tick, value: 0.5 });
        let area = Rect::from_min_max(pos2(0., 0.), pos2(480., 10.));
        let position = |p: AutoPoint| pos2(p.tick as f32 - 120., 5.);
        let pick = |p: &[_], x| hit(p, area, position, pos2(x, 5.)).map(|p| p.tick);
        assert_eq!(pick(&points[..1], 0.), None);
        assert_eq!(pick(&points[3..], 480.), None);
        assert_eq!(pick(&points, 0.), Some(120));
        assert_eq!(pick(&points, 480.), Some(600));
    }

    #[test]
    fn fallback_range_includes_prepared_values_and_removed_lanes_are_explicit() {
        let target = ParamTarget {
            insert: None,
            id: 17,
        };
        let points = [
            AutoPoint {
                tick: 0,
                value: 0.0,
            },
            AutoPoint {
                tick: 480,
                value: 1.0,
            },
        ];
        let mut clip = Clip {
            allocation: Default::default(),
            id: ClipId(1),
            name: "Answer".into(),
            len: 3840,
            next_note: 1,
            audio: None,
            comp: None,
            notes: Default::default(),
            automation: vec![],
            midi: Default::default(),
        };
        assert_eq!(
            preview(Some(&clip), Some(target), &points),
            Preview::Removed
        );
        assert_eq!(preview(None, Some(target), &points), Preview::Unchanged);
        clip.automation.push(model::Automation {
            target,
            points: vec![
                AutoPoint {
                    tick: 0,
                    value: 5.0,
                },
                AutoPoint {
                    tick: 480,
                    value: 10.0,
                },
            ],
        });
        let change = preview(Some(&clip), Some(target), &points);
        assert_eq!(change, Preview::Points(&clip.automation[0].points));
        assert_eq!(fallback_range(&points, &change), (0.0, 10.0));
    }
}
