//! Native playback follows elapsed seconds. Warped turns follow the ruler.
use super::*;
use crate::{
    model::{
        AudioClip,
        tempo::{seconds_between, seconds_from_origin, tick_after},
    },
    ui::next::{
        audio::{self as edit, Target},
        waveform::Waveform,
    },
};
use egui::{Color32, PointerButton, Pos2};

pub(super) struct Block<'a> {
    axis: Axis,
    area: Rect,
    placement: Placement,
    project: &'a Project,
    len: u32,
    duration: f64,
    warped: bool,
    tick: f64,
    elapsed: f64,
}

impl<'a> Block<'a> {
    pub fn new(
        axis: Axis,
        rect: Rect,
        placement: Placement,
        project: &'a Project,
        len: u32,
        audio: &AudioClip,
    ) -> Self {
        let area = rect
            .with_min_y(rect.top() + SPACE_XL)
            .shrink2(egui::Vec2::Y * SPACE_XS);
        let start = f64::from(placement.start);
        let tick = if area.left() <= axis.x(start) {
            start
        } else {
            axis.at(area.left()).max(start)
        };
        let origin = f64::from(placement.start) - f64::from(placement.offset);
        let warp = audio.warped();
        let (elapsed, duration) = if let Some(map) = warp {
            (tick - origin, map.ticks)
        } else {
            let rate = audio
                .media
                .pcm()
                .map_or(audio.media.sample_rate, |p| p.sample_rate);
            (
                seconds_from_origin(&project.tempo_changes, project.tempo.bpm, origin, tick),
                audio.region(rate).len().max(1) as f64 / f64::from(rate),
            )
        };
        Self {
            axis,
            area,
            placement,
            project,
            len,
            duration,
            warped: warp.is_some(),
            tick,
            elapsed,
        }
    }

    fn turn(&self, x: f32) -> f64 {
        let end = self.axis.at(x);
        (self.elapsed + self.interval(self.tick, end)) / self.duration
    }

    fn interval(&self, from: f64, to: f64) -> f64 {
        if self.warped {
            (to - from).max(0.)
        } else {
            seconds_between(
                &self.project.tempo_changes,
                self.project.tempo.bpm,
                from,
                to,
            )
        }
    }

    fn x(&self, turn: f64) -> f32 {
        let delta = turn * self.duration - self.elapsed;
        if delta < -1e-8 {
            return f32::NEG_INFINITY;
        }
        if self.warped {
            return self.axis.x(self.tick + delta);
        }
        self.axis.x(tick_after(
            &self.project.tempo_changes,
            self.project.tempo.bpm,
            self.tick,
            delta.max(0.),
        ))
    }

    fn gain_y(&self, gain: f32) -> f32 {
        egui::remap_clamp(
            edit::level(gain),
            edit::FLOOR..=edit::CEILING,
            self.area.bottom()..=self.area.top(),
        )
    }

    pub fn locate(&self, ui: &mut Ui, body: &Response, id: &str) -> Response {
        let area = self.area;
        let p = ui.painter_at(area);
        let mut x = area.left() - area.height();
        while x < area.right() {
            p.line_segment(
                [pos2(x, area.bottom()), pos2(x + area.height(), area.top())],
                Stroke::new(STROKE_WIDTH, METER_HOT.gamma_multiply(0.35)),
            );
            x += SPACE_SM;
        }
        let button = Rect::from_center_size(area.center(), vec2(LAUNCH_WIDTH, BUTTON_HEIGHT))
            .intersect(area);
        let locate = ui
            .interact(button, body.id.with("locate"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Missing recording · Locate the file");
        named(&locate, &format!("{id}.locate"), "Locate missing recording");
        let bg = if locate.hovered() { CONTROL } else { PANEL };
        p.rect_filled(button, RADIUS_PILL, bg);
        p.text(
            button.center(),
            Align2::CENTER_CENTER,
            "Locate…",
            FontId::proportional(BODY),
            METER_HOT,
        );
        locate
    }

    pub fn paint(&self, painter: &Painter, audio: &AudioClip, ink: Color32) {
        let area = self.area;
        let paint = painter.with_clip_rect(painter.clip_rect().intersect(area));
        let Some(wave) = Waveform::new(audio, self.len) else {
            label(&paint, area, "Missing recording", METER_HOT);
            return;
        };
        // Walk visible pixels once, even if a one-frame source repeats thousands of times.
        let mut tick = self.tick;
        let mut elapsed = self.elapsed;
        let mut last = elapsed / self.duration;
        let mut notch = area.left() - SPACE_LG;
        let mut fades = Vec::new();
        wave.draw(&paint, area, ink, false, |x| {
            let end = self.axis.at(x).max(tick);
            elapsed += self.interval(tick, end);
            tick = end;
            let turn = elapsed / self.duration;
            if audio.looped && turn.floor() > last.floor() && x - notch >= SPACE_LG {
                let mut y = area.top();
                while y < area.bottom() {
                    paint.vline(x, y..=y + SPACE_XS, Stroke::new(HAIRLINE, TEXT_MUTED));
                    y += SPACE_SM;
                }
                paint.add(egui::Shape::convex_polygon(
                    vec![
                        pos2(x - SPACE_XS, area.top()),
                        pos2(x + SPACE_XS, area.top()),
                        pos2(x, area.top() + SPACE_XS),
                    ],
                    TEXT_MUTED,
                    Stroke::NONE,
                ));
                notch = x;
            }
            if turn < 1. || audio.looped {
                let progress = turn.fract() * f64::from(self.len);
                let level = audio.fade_in.level(progress)
                    * audio.fade_out.level(f64::from(self.len) - progress);
                if level < 1. {
                    fades.push((x, area.bottom() - area.height() * level));
                }
            }
            last = turn;
            turn
        });
        for (x, y) in fades {
            paint.vline(
                x,
                area.top()..=y,
                Stroke::new(STROKE_WIDTH, GROUND.gamma_multiply(0.65)),
            );
            paint.vline(x, y..=y + HAIRLINE, Stroke::new(STROKE_WIDTH, TEXT));
        }
        paint.hline(
            area.x_range(),
            self.gain_y(audio.gain),
            Stroke::new(HAIRLINE, TEXT),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Knob {
    Gain,
    Length(bool),
    Bend(bool),
}

impl Knob {
    fn name(self) -> (&'static str, &'static str) {
        match self {
            Self::Gain => ("gain", "Clip gain"),
            Self::Length(true) => ("fade.in", "Fade in"),
            Self::Length(false) => ("fade.out", "Fade out"),
            Self::Bend(true) => ("fade.in.curve", "Bend fade in"),
            Self::Bend(false) => ("fade.out.curve", "Bend fade out"),
        }
    }

    fn draw(self, p: &Painter, point: Pos2) {
        let size = SPACE_SM;
        match self {
            Self::Gain => {
                p.circle(point, size * 0.75, TEXT, Stroke::new(HAIRLINE, GROUND));
            }
            Self::Length(_) => {
                p.rect(
                    Rect::from_center_size(point, egui::Vec2::splat(size)),
                    RADIUS_MARKER,
                    TEXT,
                    Stroke::new(HAIRLINE, GROUND),
                    StrokeKind::Outside,
                );
            }
            Self::Bend(_) => {
                p.circle(point, size * 0.5, GROUND, Stroke::new(STROKE_WIDTH, TEXT));
            }
        }
    }
}

impl Block<'_> {
    fn point(&self, knob: Knob, audio: &AudioClip, turn: f64) -> Pos2 {
        let side = match knob {
            Knob::Gain => return pos2(self.area.center().x, self.gain_y(audio.gain)),
            Knob::Length(side) | Knob::Bend(side) => side,
        };
        let fade = if side { audio.fade_in } else { audio.fade_out };
        let fraction = match knob {
            Knob::Bend(_) => 0.5,
            _ => 1.,
        };
        let reach = fraction * f64::from(fade.ticks) / f64::from(self.len);
        let x = self.x(turn + if side { reach } else { 1. - reach });
        let y = if fraction == 1. {
            self.area.top()
        } else {
            self.area.bottom() - self.area.height() * fade.level(f64::from(fade.ticks) * fraction)
        };
        pos2(x, y)
    }

    fn adjust(&self, knob: Knob, audio: &mut AudioClip, turn: f64, pos: Pos2) -> String {
        let level = egui::remap_clamp(pos.y, self.area.y_range(), 1.0..=0.0);
        match knob {
            Knob::Gain => {
                let db = egui::lerp(edit::FLOOR..=edit::CEILING, level);
                audio.gain = edit::gain((db * 10.).round() / 10.);
                edit::gain_label(audio.gain)
            }
            Knob::Length(side) => {
                let fade = if side {
                    &mut audio.fade_in
                } else {
                    &mut audio.fade_out
                };
                let distance = (self.turn(pos.x) - turn).clamp(0., 1.);
                let ticks = if side { distance } else { 1. - distance } * f64::from(self.len);
                fade.ticks = ticks.round() as u32;
                format!("{} ticks", fade.ticks)
            }
            Knob::Bend(side) => {
                let fade = if side {
                    &mut audio.fade_in
                } else {
                    &mut audio.fade_out
                };
                fade.curve = ((level - 0.5) * 4.).clamp(-1., 1.);
                format!("{:+.2}", fade.curve)
            }
        }
    }

    pub fn edit(
        &self,
        ui: &mut Ui,
        frame: &LaneFrame<'_>,
        clip: &Clip,
        track: TrackId,
        ink: Color32,
        timeline: &mut Timeline,
    ) {
        let Some(audio) = &clip.audio else { return };
        let painter = ui.painter_at(self.axis.rect);
        let id = format!(
            "timeline.placement.{}.{}.audio",
            track.0, self.placement.start
        );
        let target = Target::new(frame.view.epoch(), clip);
        let turn = if audio.looped {
            (self.elapsed / self.duration + 1e-8).floor()
        } else {
            0.
        };
        let mut next = std::borrow::Cow::Borrowed(audio.as_ref());
        let mut release = false;
        let mut controls = [None; 5];
        let mut tip = None;
        let extent = self.area.expand(SPACE_XS);
        let map = self.project.tempo_changes.iter().fold(
            egui::Id::unique(("audio tempo", self.project.tempo.bpm.to_bits())),
            |id, c| id.with((c.tick, c.bpm.to_bits(), c.ramp)),
        );
        for (slot, knob) in controls.iter_mut().zip([
            Knob::Length(true),
            Knob::Length(false),
            Knob::Bend(true),
            Knob::Bend(false),
            Knob::Gain,
        ]) {
            if let Knob::Bend(side) = knob
                && (if side { audio.fade_in } else { audio.fade_out }).ticks == 0
            {
                continue;
            }
            let point = self.point(knob, audio, turn);
            if !extent.contains(point) {
                continue;
            }
            // Keep the bottom corner available for placement length.
            let grip = Rect::from_center_size(point, egui::Vec2::splat(SPACE_LG))
                .intersect(self.area.expand2(egui::Vec2::Y * SPACE_SM));
            let (suffix, name) = knob.name();
            let response = ui
                .interact(grip, ui.scope_id().with((&id, knob)), Sense::drag())
                .on_hover_cursor(if matches!(knob, Knob::Length(_)) {
                    egui::CursorIcon::ResizeHorizontal
                } else {
                    egui::CursorIcon::ResizeVertical
                });
            named(&response, &format!("{id}.{suffix}"), name);
            let shown = (
                target.clone(),
                self.placement,
                self.area,
                self.axis.first,
                self.axis.span,
                map,
            );
            if kit::press_target(&response, shown, PointerButton::Primary).is_some()
                && (response.dragged() || response.drag_stopped())
                && let Some(pos) = response.interact_pointer_pos()
            {
                let help = self.adjust(knob, next.to_mut(), turn, pos);
                tip = Some((pos, help));
                release = response.drag_stopped();
            }
            *slot = Some(knob);
        }
        self.paint(&painter, &next, ink);
        for knob in controls.into_iter().flatten() {
            let point = self.point(knob, &next, turn);
            if extent.contains(point) {
                knob.draw(&painter, point);
            }
        }
        if let Some((pos, tip)) = tip {
            let rect = Rect::from_center_size(
                pos2(
                    pos.x.clamp(self.axis.rect.left(), self.axis.rect.right()),
                    self.area.top() - SPACE_MD,
                ),
                vec2(ROW_HEIGHT * 2., SPACE_LG),
            );
            painter.rect_filled(rect, RADIUS_SMALL, GROUND);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                tip,
                FontId::monospace(CAPTION),
                TEXT,
            );
        }
        if release
            && let Some(reply) = target.submit(
                frame.handle,
                clip,
                &next,
                Some((track, self.placement, self.project)),
            )
        {
            timeline.changes.push(reply);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClipId, TempoChange, audio::MediaRef};

    #[test]
    fn native_waveform_and_both_fade_grips_share_the_playback_clock() {
        let mut project = crate::command::Session::default().project;
        project.tempo.bpm = 120.;
        project.tempo_changes.push(TempoChange {
            tick: 960,
            bpm: 60.,
            ramp: false,
        });
        let mut audio = AudioClip::new(MediaRef {
            sha256: "af".repeat(32),
            ext: "wav".into(),
            frames: 96_000,
            sample_rate: 48_000,
            channels: 2,
            pcm: None,
        });
        let axis = Axis {
            first: 0.,
            span: 3840.,
            rect: Rect::from_min_size(pos2(0., 0.), vec2(768., 82.)),
        };
        let p = Placement {
            clip: ClipId(1),
            start: 480,
            len: 3360,
            offset: 480,
        };
        let build = |p: Placement, first| {
            Block::new(
                axis,
                axis.rect.with_min_x(axis.x(first)),
                p,
                &project,
                3840,
                &audio,
            )
        };
        let all = build(p, p.start);
        let right = build(
            Placement {
                start: 960,
                offset: 960,
                len: 2880,
                ..p
            },
            960,
        );
        let scrolled = build(p, 1440);
        // 960 ticks at 120 and 480 at 60 are one second, half the source.
        let half = axis.x(1440.);
        for block in [&all, &right, &scrolled] {
            assert_eq!(block.turn(half), 0.5);
            assert_eq!(block.x(0.5), half);
        }
        let lead = build(Placement { start: 0, ..p }, 0);
        assert_eq!(lead.turn(0.), 0.125);
        for side in [true, false] {
            let knob = Knob::Length(side);
            all.adjust(knob, &mut audio, 0., pos2(half, 0.));
            assert_eq!(all.point(knob, &audio, 0.).x, half);
        }
        assert_eq!((audio.fade_in.ticks, audio.fade_out.ticks), (1920, 1920));
    }
}
