//! Source-frame edits never rewrite the recording.
mod markers;
mod warp;
use super::{ClipView, control, kit, tokens::*};
use crate::{
    model::{AudioClip, audio::Fade},
    ui::next::{
        audio::{self, Target},
        waveform::Waveform,
    },
};
use egui::{
    Align2, DragValue, FontId, PointerButton, Rect, Role, Sense, Stroke, Ui, WidgetInfo, pos2, vec2,
};

#[derive(Default)]
pub(super) struct Editor {
    drag: Option<(Target, AudioClip)>,
}

struct Panel<'a> {
    ctx: &'a ClipView<'a>,
    target: Target,
    next: AudioClip,
    held: bool,
    changed: bool,
}

impl Editor {
    pub fn show(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let Some(source) = &ctx.clip.audio else {
            return;
        };
        let target = Target::new(ctx.epoch, ctx.clip);
        let next = self
            .drag
            .take()
            .filter(|(seen, _)| *seen == target)
            .map_or_else(
                || source.as_ref().clone(),
                |(_, mut draft)| {
                    draft.media = source.media.clone();
                    draft
                },
            );
        let mut panel = Panel {
            ctx,
            target,
            next,
            held: false,
            changed: false,
        };
        ui.push_id(std::sync::Arc::as_ptr(source), |ui| {
            let width = TIMELINE_LABEL_WIDTH + SPACE_XXL;
            let height = ui.available_height().clamp(
                ROW_HEIGHT * 4.,
                ui.clip_rect().height().max(ROW_HEIGHT * 4.),
            );
            if ui.available_width() >= width + CLIP_WIDTH + SPACE_MD {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        panel.controls(ui);
                    });
                    panel.graph(ui, height);
                });
            } else {
                panel.graph(ui, ROW_HEIGHT * 3.);
                panel.controls(ui);
            }
        });
        if panel.held {
            panel.next.media.pcm = None;
            self.drag = Some((panel.target, panel.next));
        } else if panel.changed {
            let _ = panel.target.submit(ctx.handle, ctx.clip, &panel.next, None);
        }
    }
}

impl Panel<'_> {
    fn field(&mut self, response: egui::Response, id: &str, label: &str) {
        let response = control(response, &self.ctx.id(&format!("audio.{id}")), label);
        let valid =
            kit::press_target(&response, self.target.clone(), PointerButton::Primary).is_some();
        if valid {
            self.held |= response.dragged();
            self.changed |= response.changed() || response.drag_stopped();
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        self.warp_controls(ui);
        ui.horizontal(|ui| {
            for (id, label, on) in [
                ("loop", "Loop", self.next.looped),
                ("reverse", "Reverse", self.next.reverse),
            ] {
                ui.label(label);
                let mut value = on;
                let response =
                    kit::toggle(ui, &self.ctx.id(&format!("audio.{id}")), label, &mut value);
                if kit::clicked_on(&response, self.target.clone()) {
                    if id == "loop" {
                        self.next.looped = value;
                    } else {
                        self.next.reverse = value;
                    }
                    self.changed = true;
                }
            }
        });
        ui.horizontal(|ui| {
            let mut db = audio::level(self.next.gain);
            ui.label("Gain");
            let r = ui.add(
                egui::Slider::new(&mut db, audio::FLOOR..=audio::CEILING)
                    .show_value(false)
                    .step_by(0.1)
                    .clamping(egui::SliderClamping::Edits),
            );
            if r.changed() {
                self.next.gain = audio::gain(db);
            }
            self.field(r, "gain", "Clip gain");
            ui.monospace(audio::gain_label(self.next.gain));
        });
        egui::Grid::new("source")
            .num_columns(3)
            .spacing(vec2(SPACE_SM, SPACE_XS))
            .show(ui, |ui| {
                ui.label("Start");
                let r = ui.add(
                    DragValue::new(&mut self.next.start)
                        .range(0..=self.next.end - 1)
                        .update_while_editing(false),
                );
                self.field(r, "start", "First source frame");
                ui.label("frames");
                ui.end_row();
                ui.label("End");
                let r = ui.add(
                    DragValue::new(&mut self.next.end)
                        .range(self.next.start + 1..=self.next.media.frames)
                        .update_while_editing(false),
                );
                self.field(r, "end", "End frame (exclusive)");
                ui.label("frames");
                ui.end_row();
                self.next.fade_in = self.fade(ui, "in", "Fade in", self.next.fade_in);
                self.next.fade_out = self.fade(ui, "out", "Fade out", self.next.fade_out);
            });
    }

    fn fade(&mut self, ui: &mut Ui, id: &str, label: &str, mut fade: Fade) -> Fade {
        ui.label(label);
        let length = ui.add(
            DragValue::new(&mut fade.ticks)
                .range(0..=self.ctx.clip.len)
                .update_while_editing(false)
                .suffix(" t"),
        );
        self.field(
            length,
            &format!("fade.{id}"),
            &format!("{label} length in ticks"),
        );
        let curve = ui.add(
            DragValue::new(&mut fade.curve)
                .range(-1.0..=1.0)
                .speed(0.01)
                .fixed_decimals(2)
                .update_while_editing(false),
        );
        self.field(
            curve,
            &format!("fade.{id}.curve"),
            &format!("{label} curve"),
        );
        ui.end_row();
        fade
    }
}

impl Panel<'_> {
    fn graph(&mut self, ui: &mut Ui, height: f32) {
        let (r, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        if !r.is_positive() {
            return;
        }
        response.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Audio waveform"));
        control(response, &self.ctx.id("audio.waveform"), "Audio waveform");
        let p = ui.painter_at(r);
        p.rect_filled(r, RADIUS_SMALL, GROUND);
        let area = r.shrink(SPACE_SM);
        let plot = area.with_min_y(area.top() + ROW_HEIGHT);
        if !plot.is_positive() {
            return;
        }
        if self.next.media.pcm().is_none() {
            p.text(
                plot.center(),
                Align2::CENTER_CENTER,
                "Recording missing",
                FontId::proportional(BODY),
                TEXT_MUTED,
            );
            return;
        };
        let frames = self.next.media.frames;
        let x = |clip: &AudioClip, frame: u64| {
            let fraction = clip.warped().map_or_else(
                || frame as f64 / frames as f64,
                |m| m.warp.tick_at(&clip.media, frame) / f64::from(m.warp.duration(&clip.media)),
            );
            egui::lerp(
                area.x_range(),
                (if clip.reverse {
                    1. - fraction
                } else {
                    fraction
                }) as f32,
            )
        };
        let old = self.ctx.clip.audio.as_ref().unwrap();
        let y = area.top() + SPACE_XS;
        for (start, label, id, at) in [
            (true, "Start", "start", old.start),
            (false, "End", "end", old.end),
        ] {
            let dx = x(old, at);
            let handle = Rect::from_center_size(pos2(dx, y), vec2(SPACE_LG, SPACE_LG));
            let response = ui
                .interact(handle, ui.scope_id().with(("trim", start)), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            let name = format!("Trim {label}");
            let response = control(response, &self.ctx.id(&format!("audio.brace.{id}")), &name);
            if kit::press_target(
                &response,
                (self.target.clone(), area),
                PointerButton::Primary,
            )
            .is_some()
                && (response.dragged() || response.drag_stopped())
            {
                let Some(pointer) = response.interact_pointer_pos() else {
                    continue;
                };
                let fraction = f64::from((pointer.x - area.left()) / area.width()).clamp(0., 1.);
                let fraction = if old.reverse { 1. - fraction } else { fraction };
                let frame = old
                    .warped()
                    .map_or_else(
                        || fraction * frames as f64,
                        |m| {
                            m.warp.frame_at(
                                &old.media,
                                fraction * f64::from(m.warp.duration(&old.media)),
                            )
                        },
                    )
                    .round() as u64;
                if start {
                    self.next.start = frame.min(old.end - 1);
                } else {
                    self.next.end = frame.max(old.start + 1).min(frames);
                }
                self.held |= response.dragged();
                self.changed |= response.drag_stopped();
            }
        }
        let left = x(&self.next, self.next.start);
        let right = x(&self.next, self.next.end);
        let selected = plot.with_min_x(left.min(right)).with_max_x(left.max(right));
        let trim = self.next.start != 0 || self.next.end != frames;
        let ink = self.ctx.color;
        if trim {
            let mut context = AudioClip::new(self.next.media.clone());
            context.reverse = self.next.reverse;
            context.warp = self.next.warp.clone();
            if let Some(full) = Waveform::new(&context, self.ctx.clip.len) {
                full.overview(&p, plot, LINE_STRONG, true);
            }
            p.rect_filled(selected, egui::CornerRadius::ZERO, GROUND);
        }
        if let Some(wave) = Waveform::new(&self.next, self.ctx.clip.len) {
            wave.overview(&p, selected, ink, true);
        }
        for x in [left, right] {
            p.vline(x, y..=plot.bottom(), Stroke::new(HAIRLINE, TEXT_MUTED));
            p.rect_filled(
                Rect::from_center_size(pos2(x, y), vec2(SPACE_SM, SPACE_MD)),
                RADIUS_MARKER,
                TEXT,
            );
        }
        p.hline(selected.x_range(), y, Stroke::new(STROKE_WIDTH, TEXT));
        if self.next.warped().is_some() {
            self.markers(ui, &p, plot);
            return;
        }
        let seconds = frames as f64 / f64::from(self.next.media.sample_rate);
        let divisions = (plot.width() / (ROW_HEIGHT * 2.)).floor().clamp(1., 12.) as u32;
        for i in 0..divisions {
            let ratio = f64::from(i) / f64::from(divisions);
            let time = if self.next.reverse { 1. - ratio } else { ratio };
            let tick_x = egui::lerp(plot.x_range(), ratio as f32);
            p.text(
                pos2(tick_x, plot.top() - SPACE_XS),
                Align2::LEFT_BOTTOM,
                format!("{:.2} s", time * seconds),
                FontId::monospace(CAPTION),
                TEXT_MUTED,
            );
        }
    }
}
