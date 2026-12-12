//! The arrangement overview, sections, ruler and tempo share one time axis.
use super::*;

pub(super) struct Source<'a> {
    pub project: &'a Project,
    pub handle: &'a Handle,
    pub epoch: u64,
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
        let height = SPACE_XS * 2.0 + SPACE_XL + ROW_HEIGHT * 3.0 + SPACE_XL + SPACE_MD;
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
        let markers = row("", SPACE_XL);
        let brace = row("Loop", SPACE_MD);
        let ruler = row("Bars", ROW_HEIGHT);
        let tempo = row("Tempo", ROW_HEIGHT);
        let axis = self.ruler(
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
        let add_rect = Rect::from_min_max(
            pos2(card.left() + SPACE_XS, markers.top()),
            pos2(markers.left() - SPACE_XS, markers.bottom()),
        );
        let add = ui.place(add_rect, egui::Button::new("+ Locator").small());
        named(&add, "timeline.marker.add", "Add locator at cursor");
        if add.clicked() {
            self.command(
                source.handle,
                "Add locator",
                vec![Command::AddMarker {
                    tick: self.cursor,
                    name: format!("Locator {}", project.markers.len() + 1),
                }],
            );
        }
        self.locators(ui, axis, markers, brace, &source);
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
        tempo_changes(ui, axis, tempo, project);
        axis
    }
}

fn tempo_changes(ui: &Ui, axis: Axis, row: Rect, project: &Project) {
    let changes = std::iter::once((0, project.tempo.bpm))
        .chain(project.tempo_changes.iter().map(|t| (t.tick, t.bpm)));
    let (low, high) = changes.clone().fold(
        (project.tempo.bpm, project.tempo.bpm),
        |(lo, hi), (_, bpm)| (lo.min(bpm), hi.max(bpm)),
    );
    let mut changes = changes.peekable();
    while let Some((tick, bpm)) = changes.next() {
        let end = changes.peek().map_or(u32::MAX, |(t, _)| *t);
        let Some(r) = interval(axis, row, f64::from(tick), f64::from(end)) else {
            continue;
        };
        let paint = ui.painter_at(r);
        let normalized = if high > low {
            ((bpm - low) / (high - low)) as f32
        } else {
            0.5
        };
        let y = r.bottom() - SPACE_SM - normalized * SPACE_XS;
        paint.hline(r.x_range(), y, Stroke::new(HAIRLINE, LINE_STRONG));
        let text = format!("{bpm:.1} BPM");
        let mut caption = r;
        caption.max.y -= SPACE_XS;
        if axis.x(f64::from(tick)) >= row.left() {
            let c = pos2(r.left() + SPACE_XS, y);
            let d = SPACE_XS;
            paint.add(egui::Shape::convex_polygon(
                vec![
                    c - egui::Vec2::Y * d,
                    c + egui::Vec2::X * d,
                    c + egui::Vec2::Y * d,
                    c - egui::Vec2::X * d,
                ],
                TEXT_MUTED,
                Stroke::NONE,
            ));
            caption.min.x += SPACE_SM;
        }
        number(&paint, caption, &text, TEXT_MUTED);
        marker(ui, &format!("timeline.tempo.marker.{tick}"), &text, r);
    }
}
