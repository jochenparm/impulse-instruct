//! The arrangement overview, sections, ruler, tempo and meter share one time axis.
use super::*;
use crate::model::{TempoChange, tempo};

pub(super) struct Source<'a> {
    pub project: &'a Project,
    pub handle: &'a Handle,
    pub epoch: u64,
    pub recording: crate::model::TimelineRecord,
}

impl Timeline {
    pub(super) fn header(
        &mut self,
        ui: &mut Ui,
        axis: Axis,
        source: Source<'_>,
        playhead: Option<u64>,
        zoom: &mut f32,
        selection: &mut EditSelection,
    ) -> Axis {
        let project = source.project;
        let height = SPACE_XS * 2.0 + SPACE_XL + ROW_HEIGHT * 4.0 + SPACE_LG;
        let (card, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let paint = ui.painter_at(card);
        paint.rect_filled(card, RADIUS_MEDIUM, PANEL);
        paint.rect_stroke(
            card,
            RADIUS_MEDIUM,
            Stroke::new(HAIRLINE, LINE),
            StrokeKind::Inside,
        );

        let mut y = card.top() + SPACE_XS;
        let mut row = |name: &str, height| {
            let head = Rect::from_min_max(
                pos2(card.left() + SPACE_SM, y),
                pos2(axis.rect.left(), y + height),
            );
            if !name.is_empty() {
                label(&paint, head, name, TEXT_MUTED);
            }
            let lane = Rect::from_min_max(head.right_top(), pos2(card.right(), head.bottom()));
            y += height;
            lane
        };
        let overview = row("", SPACE_XL);
        let sections = row("Sections", ROW_HEIGHT);
        let ruler = row("Bars", ROW_HEIGHT + SPACE_LG);
        let tempo = row("Tempo", ROW_HEIGHT);
        let (axis, response) = self.ruler(
            ui,
            Axis {
                rect: ruler,
                ..axis
            },
            project,
            zoom,
            selection,
        );
        self.overview(
            ui,
            axis,
            project,
            overview.shrink2(egui::Vec2::Y * SPACE_XS),
        );
        self.locator_context(&response, axis, &source, selection);
        self.locators(ui, axis, &source, selection);
        let meter = project.meter();
        let (mut start, mut bars) = (0_u64, 0_u64);
        for (index, slot) in project.song.slots.iter().enumerate() {
            bars += u64::from(slot.bars);
            let end = meter.tick_of_bar(bars);
            if let Some(scene) = project.scene(slot.scene)
                && let Some(rect) = interval(axis, sections, start as f64, end as f64)
            {
                let active = playhead.is_some_and(|t| (start..end).contains(&t));
                let r = rect.shrink2(vec2(HAIRLINE, SPACE_XS));
                if r.is_positive() {
                    paint.rect_filled(r, RADIUS_SMALL, if active { CONTROL } else { RAISED });
                    label(
                        &paint,
                        r,
                        &scene.name,
                        if active { TEXT } else { TEXT_MUTED },
                    );
                }
                marker(
                    ui,
                    &format!("timeline.section.slot.{index}"),
                    &scene.name,
                    rect,
                );
            }
            start = end;
        }
        paint.hline(ruler.x_range(), ruler.bottom(), Stroke::new(HAIRLINE, LINE));
        self.tempo_changes(ui, axis, tempo, project, source.handle);
        let signatures = row("Meter", ROW_HEIGHT);
        meter_changes(ui, axis, signatures, project);
        axis
    }
}

/// Emit the visible BPM line in tick coordinates, including each step's vertical edge.
fn tempo_lines(
    changes: &[TempoChange],
    base: f64,
    first: f64,
    last: f64,
    mut line: impl FnMut((f64, f64), (f64, f64)),
) {
    let (mut tick, mut bpm) = (0_f64, base);
    for next in changes.iter().map(Some).chain(std::iter::once(None)) {
        let until = next.map_or(last, |p| f64::from(p.tick));
        let (from, to) = (tick.max(first), until.min(last));
        if from < to {
            let stretch = tempo::stretch_at(changes, base, from);
            line(
                (from, stretch.bpm),
                (to, stretch.bpm + stretch.slope * (to - from)),
            );
        }
        let Some(next) = next.filter(|_| until <= last) else {
            break;
        };
        if !next.ramp && until >= first && bpm != next.bpm {
            line((until, bpm), (until, next.bpm));
        }
        (tick, bpm) = (until, next.bpm);
    }
}

impl Timeline {
    fn tempo_changes(
        &mut self,
        ui: &Ui,
        axis: Axis,
        row: Rect,
        project: &Project,
        handle: &Handle,
    ) {
        let changes = std::iter::once(TempoChange {
            tick: 0,
            bpm: project.tempo.bpm,
            ramp: false,
        })
        .chain(project.tempo_changes.iter().copied());
        let (low, high) = changes
            .clone()
            .fold((project.tempo.bpm, project.tempo.bpm), |(lo, hi), p| {
                (lo.min(p.bpm), hi.max(p.bpm))
            });
        let y = |bpm| {
            let fraction = if high > low {
                ((bpm - low) / (high - low)) as f32
            } else {
                0.5
            };
            row.bottom() - SPACE_XS - fraction * (row.height() - CAPTION - SPACE_SM)
        };
        let paint = ui.painter_at(row);
        let last = axis.first + axis.span;
        tempo_lines(
            &project.tempo_changes,
            project.tempo.bpm,
            axis.first,
            last,
            |a, b| {
                paint.line_segment(
                    [pos2(axis.x(a.0), y(a.1)), pos2(axis.x(b.0), y(b.1))],
                    Stroke::new(STROKE_WIDTH, TEXT_MUTED),
                );
            },
        );
        let mut changes = changes.peekable();
        while let Some(point) = changes.next() {
            let tick = f64::from(point.tick);
            let end = changes.peek().map_or(last, |p| f64::from(p.tick));
            let Some(r) = interval(axis, row, tick, end) else {
                continue;
            };
            let start = tick.max(axis.first);
            let visible_bpm = tempo::tempo_at(&project.tempo_changes, project.tempo.bpm, start);
            let text = format!("{visible_bpm:.1} BPM");
            let label_width = |text: &str| {
                paint
                    .layout_no_wrap(text.to_owned(), FontId::monospace(CAPTION), TEXT_MUTED)
                    .size()
                    .x
                    + SPACE_XS * 2.0
            };
            let width = label_width(&text);
            let mut caption = r;
            caption.max.y = caption.top() + CAPTION + SPACE_XS;
            if width <= r.width() {
                number(&paint, caption, &text, TEXT_MUTED);
            } else {
                let short = format!("{visible_bpm:.1}");
                let short = short.trim_end_matches(".0");
                if label_width(short) <= r.width() {
                    number(&paint, caption, short, TEXT_MUTED);
                }
            }
            if start == tick {
                paint.circle_filled(pos2(axis.x(start), y(point.bpm)), SPACE_XS * 0.75, TEXT);
            }
            let id = format!("timeline.tempo.marker.{}", point.tick);
            if point.tick != 0 && start == tick {
                let target = Rect::from_min_size(r.min, vec2(width.min(r.width()), r.height()));
                let response = ui
                    .interact(target, ui.scope_id().with(&id), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!(
                        "Edit {text} at {}",
                        project.meter().position(u64::from(point.tick))
                    ));
                named(&response, &id, &text);
                if response.hovered() || response.has_focus() {
                    paint.rect_stroke(
                        target,
                        RADIUS_SMALL,
                        Stroke::new(HAIRLINE, TEXT_MUTED),
                        StrokeKind::Inside,
                    );
                }
                self.tempo_marker_editor(&response, point, project, handle);
            } else {
                marker(ui, &id, &text, r);
            }
        }
    }
}

fn meter_changes(ui: &Ui, axis: Axis, row: Rect, project: &Project) {
    let meter = project.meter();
    let first_bar = meter.bar_of(axis.first as u64) + 1;
    let last_bar = meter.bar_of((axis.first + axis.span) as u64) + 1;
    let next = meter
        .changes
        .partition_point(|c| u64::from(c.bar) <= first_bar);
    let active = next.checked_sub(1).map_or((1, meter.num, meter.den), |i| {
        let c = meter.changes[i];
        (c.bar, c.num, c.den)
    });
    let mut changes = std::iter::once(active)
        .chain(
            meter.changes[next..]
                .iter()
                .take_while(|c| u64::from(c.bar) <= last_bar)
                .map(|c| (c.bar, c.num, c.den)),
        )
        .peekable();
    let paint = ui.painter_at(row);
    let mut label_ends = [row.left(); 2];
    while let Some((bar, num, den)) = changes.next() {
        let tick = meter.tick_of_bar(u64::from(bar - 1)) as f64;
        let end = changes
            .peek()
            .map_or(axis.first + axis.span, |(bar, _, _)| {
                meter.tick_of_bar(u64::from(*bar - 1)) as f64
            });
        if let Some(r) = interval(axis, row, tick, end) {
            if tick >= axis.first {
                paint.vline(
                    r.left(),
                    r.shrink(SPACE_XS).y_range(),
                    Stroke::new(HAIRLINE, LINE_STRONG),
                );
            }
            let signature = format!("{num}/{den}");
            let galley =
                paint.layout_no_wrap(signature.clone(), FontId::monospace(CAPTION), TEXT_MUTED);
            let left = r.left() + SPACE_XS;
            let right = left + galley.size().x + SPACE_XS;
            // Keep roomy signatures centered. Stagger close changes so e.g. 4/4 and
            // 7/8 both remain legible even when one bar is narrower than its label.
            let center = if right <= r.right() && label_ends.iter().all(|&end| end <= left) {
                label_ends = [right; 2];
                Some(row.center().y)
            } else if right <= row.right()
                && let Some(lane) = label_ends.iter().position(|&end| end <= left)
            {
                label_ends[lane] = right;
                Some(row.top() + row.height() * [0.25, 0.75][lane])
            } else {
                None
            };
            if let Some(y) = center {
                paint.galley(pos2(left, y - galley.size().y / 2.0), galley, TEXT_MUTED);
            }
            let id = format!("timeline.meter.marker.{bar}");
            let item = ui
                .interact(r, ui.scope_id().with(&id), Sense::hover())
                .on_hover_text(format!("{signature} from bar {bar}"));
            item.widget_info(|| WidgetInfo::labeled(Role::Label, true, &signature));
            probe::identify(&item, &id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_ramps_and_steps_keep_their_song_coordinates() {
        let changes = [
            TempoChange {
                tick: 100,
                bpm: 160.0,
                ramp: true,
            },
            TempoChange {
                tick: 200,
                bpm: 80.0,
                ramp: false,
            },
            TempoChange {
                tick: 300,
                bpm: 60.0,
                ramp: true,
            },
        ];
        let lines = |first, last| {
            let mut lines = Vec::new();
            tempo_lines(&changes, 120.0, first, last, |a, b| lines.push((a, b)));
            lines
        };
        assert_eq!(lines(25.0, 75.0), [((25.0, 130.0), (75.0, 150.0))]);
        assert_eq!(
            lines(150.0, 250.0),
            [
                ((150.0, 160.0), (200.0, 160.0)),
                ((200.0, 160.0), (200.0, 80.0)),
                ((200.0, 80.0), (250.0, 70.0)),
            ]
        );
        assert_eq!(lines(350.0, 400.0), [((350.0, 60.0), (400.0, 60.0))]);
    }
}
