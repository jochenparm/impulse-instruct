use super::*;
use egui::DragValue;

impl Timeline {
    pub(super) fn toolbar(
        &mut self,
        ui: &mut Ui,
        state: &mut WindowState,
        handle: &Handle,
        view: &View,
        selection: Selection,
    ) {
        let project = &view.session.project;
        let bar = project.tempo.bar_ticks();
        ui.horizontal_wrapped(|ui| {
            if kit::icon_button(
                ui,
                "timeline.play",
                "Play timeline",
                kit::icon::Icon::Play,
                view.session.perf.playing
                    && view.session.perf.song.as_ref().is_some_and(|s| s.timeline),
            )
            .clicked()
            {
                handle.user("Play timeline", Command::PlayTimeline);
            }
            ui.label("Snap");
            let menu = ui.menu_button(self.grid.name(), |ui| {
                for mode in [Grid::Bar, Grid::Beat, Grid::Sixteenth, Grid::Off] {
                    if kit::pill(
                        ui,
                        &format!("timeline.snap.{}", mode.name()),
                        mode.name(),
                        self.grid == mode,
                    )
                    .clicked()
                    {
                        self.grid = mode;
                        ui.close();
                    }
                }
            });
            probe::identify(&menu.response, "timeline.snap");
            for (id, name, factor) in [
                ("timeline.zoom.out", "−", 0.8),
                ("timeline.zoom.in", "+", 1.25),
            ] {
                if kit::button(ui, id, name)
                    .on_hover_text(if factor < 1.0 { "Zoom out" } else { "Zoom in" })
                    .clicked()
                {
                    state.timeline_zoom =
                        (state.timeline_zoom * factor).clamp(*ZOOM.start(), *ZOOM.end());
                }
            }
            if kit::button(ui, "track.add", "+ Track").clicked() {
                self.command(
                    handle,
                    "Add track",
                    vec![Command::AddTrack {
                        name: format!("Track {}", project.tracks.len() + 1),
                        role: None,
                    }],
                );
            }
            let menu = ui.menu_button("Arrange", |ui| {
                ui.set_min_width(TIMELINE_LABEL_WIDTH);
                ui.horizontal(|ui| {
                    let mut first = (self.first / f64::from(bar)).floor() as u32 + 1;
                    if field(
                        ui,
                        "timeline.viewport.first",
                        "First bar",
                        DragValue::new(&mut first).range(1..=(u32::MAX / bar).max(1)),
                    )
                    .changed()
                    {
                        self.first = f64::from((first - 1) * bar);
                    }
                });
                ui.horizontal(|ui| {
                    let mut bars = 8.0 / state.timeline_zoom;
                    if field(
                        ui,
                        "timeline.viewport.bars",
                        "Bars shown",
                        DragValue::new(&mut bars)
                            .range((8.0 / *ZOOM.end())..=(8.0 / *ZOOM.start()))
                            .speed(0.1),
                    )
                    .changed()
                    {
                        state.timeline_zoom = 8.0 / bars;
                    }
                });
                let section = ui.menu_button("Append section", |ui| {
                    field(
                        ui,
                        "timeline.section.bars",
                        "Bars",
                        DragValue::new(&mut self.section_bars).range(1..=u16::MAX),
                    );
                    for scene in &project.scenes {
                        if kit::button(ui, &format!("timeline.section.{}", scene.id.0), &scene.name)
                            .clicked()
                        {
                            self.command(
                                handle,
                                "Append section",
                                vec![Command::AppendSection {
                                    scene: scene.id,
                                    bars: self.section_bars,
                                }],
                            );
                            ui.close();
                        }
                    }
                });
                probe::identify(&section.response, "timeline.section.append");
                let changes = ui.menu_button("Tempo changes", |ui| {
                    field(
                        ui,
                        "timeline.tempo.bar",
                        "From bar",
                        DragValue::new(&mut self.tempo_bar).range(2..=(u32::MAX / bar).max(2)),
                    );
                    field(
                        ui,
                        "timeline.tempo.bpm",
                        "BPM",
                        DragValue::new(&mut self.bpm)
                            .range(20.0..=400.0)
                            .speed(0.25)
                            .fixed_decimals(1),
                    );
                    if kit::button(ui, "timeline.tempo.set", "Set tempo change").clicked() {
                        self.command(
                            handle,
                            "Set tempo change",
                            vec![Command::SetTempoChange {
                                tick: (self.tempo_bar - 1).saturating_mul(bar),
                                bpm: Some(self.bpm),
                            }],
                        );
                        ui.close();
                    }
                    for t in &project.tempo_changes {
                        if kit::button(
                            ui,
                            &format!("timeline.tempo.remove.{}", t.tick),
                            &format!("Remove {:.1} BPM at tick {}", t.bpm, t.tick),
                        )
                        .clicked()
                        {
                            self.command(
                                handle,
                                "Remove tempo change",
                                vec![Command::SetTempoChange {
                                    tick: t.tick,
                                    bpm: None,
                                }],
                            );
                            ui.close();
                        }
                    }
                });
                probe::identify(&changes.response, "timeline.tempo");
                let loop_menu = ui.menu_button("Loop", |ui| {
                    field(
                        ui,
                        "timeline.loop.start",
                        "From tick",
                        DragValue::new(&mut self.loop_region.start),
                    );
                    field(
                        ui,
                        "timeline.loop.end",
                        "To tick",
                        DragValue::new(&mut self.loop_region.end),
                    );
                    ui.add_enabled_ui(self.loop_region.start < self.loop_region.end, |ui| {
                        if kit::button(ui, "timeline.loop.set", "Set loop").clicked() {
                            handle.user(
                                "Set loop",
                                Command::SetLoopRegion {
                                    region: Some(self.loop_region),
                                },
                            );
                            ui.close();
                        }
                    });
                    if project.loop_region.is_some()
                        && kit::button(ui, "timeline.loop.clear", "Clear loop").clicked()
                    {
                        handle.user("Clear loop", Command::SetLoopRegion { region: None });
                        ui.close();
                    }
                });
                probe::identify(&loop_menu.response, "timeline.loop");
                let placement = ui.menu_button("Placements", |ui| {
                    field(
                        ui,
                        "timeline.placement.start",
                        "Start tick",
                        DragValue::new(&mut self.cursor),
                    );
                    field(
                        ui,
                        "timeline.placement.length",
                        "Length",
                        DragValue::new(&mut self.len).range(1..=u32::MAX),
                    );
                    if let Selection::Clip(_, clip) = selection
                        && kit::button(ui, "timeline.placement.place", "Place selected clip")
                            .clicked()
                    {
                        self.command(
                            handle,
                            "Place clip",
                            vec![Command::PlaceClip {
                                clip,
                                start: self.cursor,
                                len: self.len,
                            }],
                        );
                        ui.close();
                    }
                    for track in &project.tracks {
                        let menu = ui.menu_button(&track.name, |ui| {
                            for clip in &track.clips {
                                if kit::button(
                                    ui,
                                    &format!("timeline.place.{}", clip.id.0),
                                    &clip.name,
                                )
                                .clicked()
                                {
                                    self.command(
                                        handle,
                                        "Place clip",
                                        vec![Command::PlaceClip {
                                            clip: clip.id,
                                            start: self.cursor,
                                            len: clip.len,
                                        }],
                                    );
                                    ui.close();
                                }
                            }
                        });
                        probe::identify(&menu.response, &format!("timeline.clips.{}", track.id.0));
                    }
                    if let Some((track, p)) = self.selected {
                        if kit::button(ui, "timeline.placement.edit", "Move / resize").clicked() {
                            self.edit(
                                handle,
                                track,
                                p,
                                Placement {
                                    start: self.cursor,
                                    len: self.len,
                                    ..p
                                },
                            );
                            ui.close();
                        }
                        if kit::button(ui, "timeline.placement.remove", "Remove").clicked() {
                            self.command(
                                handle,
                                "Remove placement",
                                vec![Command::RemovePlacement {
                                    track,
                                    start: p.start,
                                }],
                            );
                            ui.close();
                        }
                    }
                });
                probe::identify(&placement.response, "timeline.placement");
            });
            probe::identify(&menu.response, "timeline.arrange");
        });
    }
}
fn field(ui: &mut Ui, id: &str, label: &str, value: DragValue<'_>) -> Response {
    ui.horizontal(|ui| {
        ui.label(label);
        let response = ui.add(value).accessible_name(label);
        probe::identify(&response, id);
        response
    })
    .inner
}
