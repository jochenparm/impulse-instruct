//! Stacked performances of one Timeline placement. A pick edits the shared clip.
use super::*;
use crate::model::{Comp, Note, Take, TakeId};
use kit::icon::Icon;

#[derive(Clone)]
pub(super) struct Source {
    epoch: u64,
    track: TrackId,
    clip: Arc<Clip>,
    placement: Placement,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.track == other.track
            && self.placement == other.placement
            && Arc::ptr_eq(&self.clip, &other.clip)
    }
}

impl Source {
    fn matches(&self, project: &Project) -> bool {
        project.clip(self.clip.id).is_some_and(|(owner, c)| {
            owner.id == self.track
                && Arc::ptr_eq(&self.clip, c)
                && owner.timeline.contains(&self.placement)
        })
    }

    pub(super) fn caption(&self) -> String {
        let n = self.clip.comp.as_ref().unwrap().takes.len();
        format!(
            "{n} take{} · {}",
            if n == 1 { "" } else { "s" },
            self.clip.name
        )
    }
}

impl Timeline {
    fn comp_edit(
        &mut self,
        frame: &LaneFrame<'_>,
        source: &Source,
        label: &str,
        cmds: Vec<Command>,
    ) {
        let source = source.clone();
        let tx = Transaction {
            author: Author::User,
            label: label.to_owned(),
            at: At::Now,
            cmds,
        };
        self.message.clear();
        self.changes.push(frame.handle.submit_checked(
            source.epoch,
            tx,
            "The clip or its takes changed. Try again.",
            move |project| source.matches(project),
        ));
    }

    pub(super) fn flatten_button(&mut self, ui: &mut Ui, frame: &LaneFrame<'_>, source: &Source) {
        let clip = source.clip.id;
        let button = kit::icon_action(
            ui,
            &format!("timeline.comp.{}.flatten", clip.0),
            "Flatten comp",
            Icon::Flatten,
        )
        .on_hover_text("Keep the assembled clip and remove its takes. Undo restores them.");
        if kit::clicked_on(&button, source.clone()) {
            self.comp_edit(
                frame,
                source,
                "Flatten comp",
                vec![Command::FlattenComp { clip }],
            );
        }
    }

    pub(super) fn take_lanes(
        &mut self,
        ui: &mut Ui,
        frame: &LaneFrame<'_>,
        axis: Axis,
        labels: f32,
        track: &Track,
        selection: &EditSelection,
    ) -> Option<Source> {
        if !track.clips.iter().any(|clip| clip.comp.is_some()) {
            return None;
        }
        // Several placed clips may have takes. Follow the selected placement,
        // preferring one on screen when the musician scrolls to another clip.
        let (&placement, clip) = track
            .timeline
            .iter()
            .filter_map(|p| {
                let c = track
                    .clips
                    .iter()
                    .find(|c| c.id == p.clip && c.comp.is_some())?;
                Some((p, c))
            })
            .max_by_key(|(p, _)| {
                (
                    interval(axis, axis.rect, p.start.into(), p.end().into()).is_some(),
                    selection.has_placement(track.id, **p),
                    std::cmp::Reverse(p.start),
                )
            })?;
        let source = Source {
            epoch: frame.view.epoch(),
            track: track.id,
            clip: clip.clone(),
            placement,
        };
        let comp = clip.comp.as_ref()?;
        let bounds = pitch_range(comp);
        // A meter edit can move a bar or beat without changing the visible span.
        let grid = egui::Id::unique(("timeline.snap", frame.grid));
        let color = TRACKS[usize::from(track.color)].1;
        // A short viewport can still show three passes and the Add Track row.
        let narrow = labels - 2. * SPACE_SM < 4. * BUTTON_HEIGHT;
        let height = if !narrow && ui.clip_rect().height() < 4. * TIMELINE_TRACK_HEIGHT {
            BUTTON_HEIGHT + SPACE_XL
        } else {
            TIMELINE_TRACK_HEIGHT
        };
        for take in comp.takes.iter().rev() {
            let (head, lane) = row(ui, labels, "", height);
            if !ui.is_rect_visible(head.union(lane)) {
                continue;
            }
            let base = format!("timeline.comp.{}.take.{}", clip.id.0, take.id.0);
            let name = format!("Take {}", take.id.0);
            let playing = frame
                .view
                .session
                .perf
                .audition
                .is_some_and(|a| a.clip == clip.id && a.take == take.id);
            let card = head.shrink2(vec2(SPACE_SM, SPACE_XS));
            let controls = card.with_min_x(card.right() - 2. * BUTTON_HEIGHT - SPACE_XS);
            let (caption, buttons) = if narrow {
                (
                    card.with_max_y(card.center().y),
                    controls.with_min_y(card.center().y),
                )
            } else {
                (card.with_max_x(controls.left()), controls)
            };
            label(
                ui.painter(),
                caption,
                &name,
                if playing { color } else { TEXT },
            );
            let mut buttons = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(&base)
                    .max_rect(buttons)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            buttons.spacing_mut().item_spacing.x = SPACE_XS;
            let solo = kit::icon_button(
                &mut buttons,
                &format!("{base}.solo"),
                if playing {
                    "End audition"
                } else {
                    "Audition take"
                },
                Icon::Solo,
                playing,
            );
            if kit::clicked_on(&solo, (source.clone(), take.id, playing)) {
                let cmd = Command::AuditionTake {
                    clip: clip.id,
                    take: (!playing).then_some(take.id),
                };
                self.comp_edit(frame, &source, "Audition take", vec![cmd]);
            }
            let delete = buttons
                .add_enabled_ui(comp.takes.len() > 1, |ui| {
                    kit::icon_action(ui, &format!("{base}.delete"), "Delete take", Icon::Delete)
                        .on_hover_text("Delete this take and return its ranges to the newest pass")
                        .on_disabled_hover_text("Flatten the comp to keep just this pass")
                })
                .inner;
            if kit::clicked_on(&delete, (source.clone(), take.id)) {
                self.comp_edit(
                    frame,
                    &source,
                    "Delete take",
                    vec![Command::DeleteTake {
                        clip: clip.id,
                        take: take.id,
                    }],
                );
            }
            let Some(rect) = interval(axis, lane, placement.start.into(), placement.end().into())
            else {
                continue;
            };
            let rect = rect.shrink2(egui::Vec2::Y * SPACE_XS);
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, RADIUS_MEDIUM, RAISED.lerp_to_gamma(color, 0.12));
            paint(
                &painter,
                axis,
                rect,
                placement,
                clip,
                color,
                Some((take, bounds)),
            );
            let response = ui
                .interact(rect, ui.scope_id().with(&base), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::Crosshair);
            named(&response, &base, &format!("{name} · Drag to pick a range"));
            if let Some((from, to)) = drag(&response, axis, frame, &source, take.id, grid)
                && let Some(area) = interval(axis, rect, from.into(), to.into())
            {
                painter.rect_filled(area, RADIUS_SMALL, color.gamma_multiply(0.25));
                painter.rect_stroke(
                    area,
                    RADIUS_SMALL,
                    Stroke::new(STROKE_WIDTH, TEXT),
                    StrokeKind::Inside,
                );
                if response.drag_stopped_by(egui::PointerButton::Primary) {
                    self.comp_edit(
                        frame,
                        &source,
                        "Pick take",
                        picks(placement, clip.len, take.id, from, to),
                    );
                }
            }
        }
        Some(source)
    }
}

fn drag(
    response: &Response,
    axis: Axis,
    frame: &LaneFrame<'_>,
    source: &Source,
    take: TakeId,
    grid: egui::Id,
) -> Option<(u32, u32)> {
    let primary = egui::PointerButton::Primary;
    let ctx = &response.ctx;
    let anchor = response.id.with("take origin");
    let target = (
        source.clone(),
        take,
        grid,
        response.rect,
        axis.first,
        axis.span,
        axis.rect.x_range(),
    );
    kit::press_target(response, target, primary)?;
    if response.drag_started_by(primary) {
        let x = ctx.input(|i| i.pointer.press_origin())?.x;
        ctx.data_mut(|d| d.insert_temp(anchor, x));
    }
    if !response.dragged_by(primary) && !response.drag_stopped_by(primary) {
        return None;
    }
    let start = ctx.data(|d| d.get_temp::<f32>(anchor))?;
    let end = response.interact_pointer_pos()?;
    if !response.rect.y_range().contains(end.y) || !axis.rect.x_range().contains(end.x) {
        return None;
    }
    let p = source.placement;
    let tick = |x| {
        let t = axis.at(x).clamp(f64::from(p.start), f64::from(p.end()));
        let grid = geometry::snap(t, frame.grid).clamp(p.start, p.end());
        // Trimmed ends are valid boundaries even when they fall between grid lines.
        [grid, p.start, p.end()]
            .into_iter()
            .min_by(|a, b| {
                (t - f64::from(*a))
                    .abs()
                    .total_cmp(&(t - f64::from(*b)).abs())
            })
            .unwrap()
    };
    let (a, b) = (tick(start), tick(end.x));
    (a != b).then_some((a.min(b), a.max(b)))
}

/// One gesture is one Undo even when a trimmed placement crosses its loop seam.
fn picks(p: Placement, len: u32, take: TakeId, from: u32, to: u32) -> Vec<Command> {
    let pick = |from, to| Command::PickTake {
        clip: p.clip,
        take,
        from,
        to,
    };
    let width = to - from;
    if width >= len {
        return vec![pick(0, len)];
    }
    let start = ((u64::from(p.offset) + u64::from(from - p.start)) % u64::from(len)) as u32;
    if width <= len - start {
        vec![pick(start, start + width)]
    } else {
        vec![pick(start, len), pick(0, width - (len - start))]
    }
}

fn pitch_range(comp: &Comp) -> (u8, u8) {
    comp.takes
        .iter()
        .flat_map(|t| t.notes.iter())
        .fold((127, 0), |(low, high), n| {
            (low.min(n.pitch), high.max(n.pitch))
        })
}

/// The comp and its passes use the same time and pitch coordinates.
pub(super) fn paint(
    painter: &Painter,
    axis: Axis,
    area: Rect,
    p: Placement,
    clip: &Clip,
    color: egui::Color32,
    pass: Option<(&Take, (u8, u8))>,
) {
    let Some(comp) = clip.comp.as_ref() else {
        return;
    };
    let from = axis.at(area.left());
    let to = axis.at(area.right());
    let inset = area.shrink2(egui::Vec2::Y * SPACE_XS);
    if axis.x(from + f64::from(clip.len)) - axis.x(from) < STROKE_WIDTH {
        painter.hline(
            area.x_range(),
            area.center().y,
            Stroke::new(STROKE_WIDTH, color),
        );
        return;
    }
    let take = pass.map(|(t, _)| t);
    // Picks address the original takes, before the assembled clip's trim and fades.
    let source = take
        .and_then(|t| t.audio.clone())
        .map(crate::model::AudioClip::new);
    let wave = source
        .as_ref()
        .and_then(|a| super::super::waveform::Waveform::new(a, clip.len));
    let timing = comp
        .timing
        .as_ref()
        .map(|clock| (clock, clock.seconds(f64::from(clip.len))));
    let (low, high) = pass.map_or_else(|| pitch_range(comp), |(_, range)| range);
    let y = |pitch: u8| {
        let row = if take.is_some() {
            inset
        } else {
            inset.with_min_y(inset.top() + CAPTION + SPACE_XS)
        };
        let row = row.shrink2(egui::Vec2::Y * SPACE_SM);
        if low == high {
            row.center().y
        } else {
            egui::lerp(
                row.bottom()..=row.top(),
                f32::from(pitch - low) / f32::from(high - low),
            )
        }
    };
    for origin in lanes::loops(p, clip.len, from, to) {
        let end = (to - origin).min(f64::from(clip.len));
        let draw = |n: &Note, ink| {
            let start = origin + f64::from(n.start);
            let stop = (start + f64::from(n.len)).min(origin + f64::from(clip.len));
            if stop > from && start >= f64::from(p.start) {
                painter.hline(
                    axis.x(start)..=axis.x(stop),
                    y(n.pitch),
                    Stroke::new(SPACE_XS, ink),
                );
            }
        };
        if let Some(t) = take {
            for n in t.notes.iter().take_while(|n| f64::from(n.start) < end) {
                draw(n, RAISED.lerp_to_gamma(color, 0.42));
            }
        }
        if let Some(wave) = &wave {
            wave.draw(
                painter,
                inset
                    .with_min_x(axis.x(origin))
                    .with_max_x(axis.x(origin + end)),
                color,
                false,
                |x| {
                    let tick = axis.at(x) - origin;
                    timing.map_or_else(
                        || tick / f64::from(clip.len),
                        |(clock, duration)| {
                            clock.seconds(tick.clamp(0., f64::from(clip.len))) / duration
                        },
                    )
                },
            );
        }
        let ranges = comp
            .ranges(clip.len)
            .take_while(|r| f64::from(r.from) < end)
            .filter(|r| take.is_none_or(|t| t.id == r.take));
        for r in ranges {
            let Some(rect) = interval(
                axis,
                inset,
                origin + f64::from(r.from),
                origin + f64::from(r.to),
            ) else {
                continue;
            };
            let ink = RAISED.lerp_to_gamma(color, if take.is_some() { 0.38 } else { 0.28 });
            painter.rect_filled(rect, RADIUS_SMALL, ink);
            if take.is_some() {
                painter.rect_stroke(
                    rect,
                    RADIUS_SMALL,
                    Stroke::new(STROKE_WIDTH, color),
                    StrokeKind::Inside,
                );
            } else {
                painter.vline(
                    rect.left(),
                    rect.y_range(),
                    Stroke::new(STROKE_WIDTH, GROUND),
                );
                painter
                    .with_clip_rect(painter.clip_rect().intersect(rect))
                    .text(
                        rect.left_top() + egui::Vec2::X * SPACE_XS,
                        Align2::LEFT_TOP,
                        format!("Take {}", r.take.0),
                        FontId::proportional(CAPTION),
                        TEXT,
                    );
            }
            // The assembled notes are already split at the exact pick edges.
            let first = clip.notes.partition_point(|n| n.start < r.from);
            for n in clip.notes[first..]
                .iter()
                .take_while(|n| n.start < r.to && f64::from(n.start) < end)
            {
                draw(n, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ClipId;

    #[test]
    fn one_drag_wraps_the_trimmed_offset_and_a_whole_loop_picks_once() {
        let clip = ClipId(17);
        let take = TakeId(2);
        let p = Placement {
            clip,
            start: 120,
            offset: 270,
            len: 400,
        };
        let pick = |from, to| Command::PickTake {
            clip,
            take,
            from,
            to,
        };
        assert_eq!(picks(p, 100, take, 130, 165), [pick(80, 100), pick(0, 15)]);
        assert_eq!(picks(p, 100, take, 200, 250), [pick(50, 100)]);
        assert_eq!(picks(p, 100, take, 201, 420), [pick(0, 100)]);
    }
}
