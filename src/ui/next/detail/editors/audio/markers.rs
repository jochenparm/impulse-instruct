//! The ruler covers the full file so the trim handles can always extend it.
use super::*;
use crate::model::{
    PPQ,
    audio::{Warp, WarpMarker},
};
use crate::ui::next::{clip_meter::ClipMeter, selection::create};
use egui::Painter;

struct Ruler<'a> {
    clip: &'a AudioClip,
    plot: Rect,
    warp: &'a Warp,
    len: u32,
}

impl Ruler<'_> {
    fn x(&self, tick: f64) -> f32 {
        let at = (tick / f64::from(self.len)) as f32;
        egui::lerp(
            self.plot.x_range(),
            if self.clip.reverse { 1. - at } else { at },
        )
    }
    fn tick(&self, x: f32) -> f64 {
        let at = f64::from((x - self.plot.left()) / self.plot.width()).clamp(0., 1.);
        (if self.clip.reverse { 1. - at } else { at }) * f64::from(self.len)
    }
    fn frame(&self, x: f32) -> u64 {
        self.warp.frame_at(&self.clip.media, self.tick(x)).round() as u64
    }
    fn location(&self, frame: u64) -> f32 {
        self.x(self.warp.tick_at(&self.clip.media, frame))
    }
    fn beats(&self, p: &Painter, meter: ClipMeter<'_>) {
        let spacing = (ROW_HEIGHT * 1.5 * self.len as f32 / self.plot.width()) as u64;
        let mut tick = 0;
        while tick < u64::from(self.len) {
            let at = self.x(tick as f64);
            p.vline(at, self.plot.y_range(), Stroke::new(HAIRLINE, LINE_STRONG));
            p.text(
                pos2(at, self.plot.top() - SPACE_XS),
                Align2::LEFT_BOTTOM,
                format!("{}.{}", meter.bar_of(tick) + 1, meter.beat_in_bar(tick) + 1),
                FontId::monospace(CAPTION),
                TEXT_MUTED,
            );
            tick = meter.next_beat(tick + spacing.saturating_sub(1));
        }
    }

    fn transients(&self, p: &Painter, hits: &[u64]) {
        let mut i = 0;
        while let Some(&hit) = hits.get(i) {
            let x = self.location(hit);
            p.vline(
                x,
                self.plot.top()..=self.plot.top() + SPACE_MD,
                Stroke::new(HAIRLINE, TEXT_MUTED),
            );
            // Skip densely packed hits which share one pixel.
            let next = self.frame(x + if self.clip.reverse { -1. } else { 1. });
            i += 1 + hits[i + 1..].partition_point(|&frame| frame < next);
        }
    }

    fn marker(&self, hits: &[u64], x: f32) -> WarpMarker {
        let frame = self.frame(x);
        let i = hits.partition_point(|&hit| hit < frame);
        let dist = |hit: u64| (self.location(hit) - x).abs();
        let frame = hits[i.saturating_sub(1)..(i + 1).min(hits.len())]
            .iter()
            .copied()
            .filter(|&hit| dist(hit) <= SPACE_SM)
            .min_by(|&a, &b| dist(a).total_cmp(&dist(b)))
            .unwrap_or(frame);
        WarpMarker {
            frame,
            tick: self.warp.tick_at(&self.clip.media, frame).round() as u32,
        }
    }
    fn snap(&self, x: f32, free: bool) -> u32 {
        let at = self.tick(x);
        let grid = f64::from(PPQ) / 4.;
        let snap = (at / grid).round() * grid;
        if !free && (self.x(snap) - x).abs() < SPACE_SM {
            snap as u32
        } else {
            at.round() as u32
        }
    }
}

impl Panel<'_> {
    pub(super) fn markers(&mut self, ui: &mut Ui, p: &Painter, plot: Rect) {
        let Some(map) = self.next.warped() else {
            return;
        };
        let warp = map.warp;
        let media = &self.next.media;
        let hits = &media.pcm().unwrap().rhythm.transients;
        let ruler = Ruler {
            clip: &self.next,
            plot,
            warp,
            len: warp.duration(media),
        };
        ruler.beats(p, self.ctx.meter);
        ruler.transients(p, hits);
        let mut edit = None;
        let add = ui
            .interact(plot, ui.scope_id().with("pin"), Sense::click())
            .on_hover_text("Double-click an attack to pin it to the ruler");
        let add = control(add, &self.ctx.id("audio.pins"), "Pin a source frame");
        let shown = (self.target.clone(), plot);
        if let Some(pos) = create::double_click(&add, self.ctx.epoch, self.ctx.project, None) {
            let marker = ruler.marker(hits, pos.x);
            let mut next = warp.clone();
            let index = next.markers.partition_point(|m| m.frame < marker.frame);
            next.markers.insert(index, marker);
            if next.check(media).is_ok() {
                edit = Some(next);
                self.changed = true;
            }
        }
        let old = self.ctx.clip.audio.as_ref().and_then(|a| a.warp.as_ref());
        for (i, pin) in warp.markers.iter().enumerate() {
            let x = ruler.x(f64::from(pin.tick));
            let hit =
                Rect::from_center_size(pos2(x, plot.center().y), vec2(SPACE_MD, plot.height()))
                    .intersect(plot);
            let r = ui
                .interact(
                    hit,
                    ui.scope_id().with(("pin", pin.frame)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            let name = format!(
                "Frame {} · tick {} · drag to move, right-click to remove",
                pin.frame, pin.tick
            );
            let r = control(r, &self.ctx.id(&format!("audio.pin.{}", pin.frame)), &name)
                .on_hover_text(name);
            let owner = (shown.clone(), pin.frame);
            let button = PointerButton::Primary;
            let drag = kit::press_target(&r, owner.clone(), button).is_some();
            let remove = kit::press_target(&r, (owner,), PointerButton::Secondary).is_some();
            let mut at = pin.tick;
            if remove && r.secondary_clicked() {
                let mut next = warp.clone();
                next.markers.remove(i);
                edit = Some(next);
                self.changed = true;
            } else if drag
                && (r.dragged_by(button) || r.drag_stopped_by(button))
                && let Some(pos) = r.interact_pointer_pos()
            {
                let lo = i.checked_sub(1).map_or(0, |j| warp.markers[j].tick);
                let hi = warp.markers.get(i + 1).map_or(ruler.len, |m| m.tick);
                at = ruler
                    .snap(pos.x, ui.input(|s| s.modifiers.alt))
                    .clamp(lo + 1, hi - 1);
                if let Some(first) = old.and_then(|w| w.markers.get(i)) {
                    p.vline(
                        ruler.x(f64::from(first.tick)),
                        plot.y_range(),
                        Stroke::new(STROKE_WIDTH, LINE_STRONG),
                    );
                }
                let mut next = warp.clone();
                next.markers[i].tick = at;
                edit = Some(next);
                self.changed |= r.drag_stopped();
                self.held |= r.dragged();
            }
            let x = ruler.x(f64::from(at));
            p.vline(x, plot.y_range(), Stroke::new(STROKE_WIDTH, TEXT));
            p.circle_filled(pos2(x, plot.top() + SPACE_XS), SPACE_XS, TEXT);
        }
        if let Some(next) = edit {
            self.next.warp = Some(next);
        }
    }
}
