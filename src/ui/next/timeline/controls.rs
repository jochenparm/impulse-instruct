use super::super::state::ZOOM;
use super::*;
use egui::DragValue;

pub(super) struct LoopDraft {
    saved: Option<LoopRegion>,
    region: LoopRegion,
}

impl Timeline {
    fn add_track(&mut self, handle: &Handle, project: &Project, window: &WindowState) {
        self.cancel_track_focus();
        self.message.clear();
        let reply = handle.submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: "Add track".into(),
            cmds: vec![Command::AddTrack {
                name: format!("Track {}", project.tracks.len() + 1),
                role: None,
            }],
        });
        self.added_track = Some(TrackAddition {
            panels: (window.detail, window.mixer),
            reply,
            committed: None,
        });
    }

    fn cancel_track_focus(&mut self) {
        if let Some(add) = self.added_track.take()
            && add.committed.is_none()
        {
            // Still report a refused command, even when it no longer owns focus.
            self.changes.push(add.reply);
        }
    }

    pub(super) fn follow_added_track(
        &mut self,
        view: &View,
        selection: &mut EditSelection,
        window: &mut WindowState,
    ) {
        let Some(add) = &mut self.added_track else {
            return;
        };
        if window.view != super::super::state::View::Timeline
            || add.panels != (window.detail, window.mixer)
        {
            self.cancel_track_focus();
            return;
        }
        if add.committed.is_none() {
            match add.reply.try_recv() {
                Ok(Ok(done)) => add.committed = Some(done),
                Ok(Err(err)) => self.message = err.to_string(),
                Err(crossbeam_channel::TryRecvError::Empty) => return,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {}
            }
        }
        if let Some(done) = &add.committed {
            if view.session.project.rev < done.rev {
                return;
            }
            if let Some(crate::command::Created::Track(track)) = done.created.first() {
                selection.reconcile(|s| s.track(*track));
                window.detail = true;
            }
        }
        self.added_track = None;
    }

    pub(super) fn toolbar(
        &mut self,
        ui: &mut Ui,
        state: &mut WindowState,
        handle: &Handle,
        project: &Project,
        view: &View,
        selection: &mut EditSelection,
    ) {
        let playing_timeline = view.session.perf.playing
            && view.session.perf.song.as_ref().is_some_and(|s| s.timeline);
        let bar = project.tempo.bar_ticks();
        // Only a submenu drawn again this frame keeps its unfinished draft.
        let previous_loop_draft = self.loop_draft.take();
        ui.horizontal_wrapped(|ui| {
            if kit::icon_button(
                ui,
                "timeline.play",
                "Play timeline",
                kit::icon::Icon::Play,
                playing_timeline,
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
                self.add_track(handle, project, state);
            }
            let form = egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
            let arrange = egui::containers::menu::MenuButton::new("Arrange").config(form);
            let (menu, _) = arrange.ui(ui, |ui| {
                ui.set_min_width(TIMELINE_LABEL_WIDTH);
                ui.horizontal(|ui| {
                    let meter = project.meter();
                    let mut first = meter.bar_of(self.first.max(0.0) as u64) as u32 + 1;
                    if field(
                        ui,
                        "timeline.viewport.first",
                        "First bar",
                        DragValue::new(&mut first).range(1..=(u32::MAX / bar).max(1)),
                    )
                    .changed()
                    {
                        self.first = meter.tick_of_bar(u64::from(first - 1)) as f64;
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
                                tick: (project.meter())
                                    .tick_of_bar(u64::from(self.tempo_bar - 1))
                                    .min(u64::from(u32::MAX))
                                    as u32,
                                bpm: Some(self.bpm),
                                ramp: None,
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
                                    ramp: None,
                                }],
                            );
                            ui.close();
                        }
                    }
                });
                probe::identify(&changes.response, "timeline.tempo");
                let loop_menu = ui.menu_button("Loop", |ui| {
                    let mut draft = previous_loop_draft.unwrap_or(LoopDraft {
                        saved: project.loop_region,
                        region: project
                            .loop_region
                            .unwrap_or(LoopRegion { start: 0, end: bar }),
                    });
                    field(
                        ui,
                        "timeline.loop.start",
                        "From tick",
                        DragValue::new(&mut draft.region.start),
                    );
                    field(
                        ui,
                        "timeline.loop.end",
                        "To tick",
                        DragValue::new(&mut draft.region.end),
                    );
                    let set = ui
                        .add_enabled_ui(draft.region.start < draft.region.end, |ui| {
                            kit::button(ui, "timeline.loop.set", "Set loop").clicked()
                        })
                        .inner;
                    let clear = draft.saved.is_some()
                        && kit::button(ui, "timeline.loop.clear", "Clear loop").clicked();
                    if set || clear {
                        let region = set.then_some(draft.region);
                        if region != draft.saved {
                            let saved = draft.saved;
                            self.changes.push(handle.submit_checked(
                                view.epoch(),
                                Transaction {
                                    author: Author::User,
                                    at: At::Now,
                                    label: if set { "Set loop" } else { "Clear loop" }.into(),
                                    cmds: vec![Command::SetLoopRegion { region }],
                                },
                                "Loop changed while the menu was open",
                                move |p| p.loop_region == saved,
                            ));
                        }
                        ui.close();
                    } else {
                        self.loop_draft = Some(draft);
                    }
                });
                probe::identify(&loop_menu.response, "timeline.loop");
                let placement = ui.menu_button("Placements", |ui| {
                    self.placements(ui, handle, view.epoch(), project, selection)
                });
                probe::identify(&placement.response, "timeline.placement");
            });
            probe::identify(&menu, "timeline.arrange");
        });
    }

    pub(super) fn placements(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        epoch: u64,
        project: &Project,
        selection: &mut EditSelection,
    ) {
        if field(
            ui,
            "timeline.placement.start",
            "Start tick",
            DragValue::new(&mut self.cursor),
        )
        .changed()
        {
            selection.choose_insertion(project, self.cursor);
        }
        field(
            ui,
            "timeline.placement.length",
            "Length",
            DragValue::new(&mut self.len).range(1..=u32::MAX),
        );
        if let Selection::Clip(track, clip) = selection.focus
            && project
                .clip(clip)
                .is_some_and(|(owner, _)| owner.id == track)
            && kit::button(ui, "timeline.placement.place", "Place selected clip").clicked()
        {
            self.command(
                handle,
                "Place clip",
                vec![Command::PlaceClip {
                    clip,
                    start: self.cursor,
                    len: self.len,
                    offset: None,
                }],
            );
            ui.close();
        }
        for track in &project.tracks {
            let menu = ui.menu_button(&track.name, |ui| {
                for clip in &track.clips {
                    if kit::button(ui, &format!("timeline.place.{}", clip.id.0), &clip.name)
                        .clicked()
                    {
                        self.command(
                            handle,
                            "Place clip",
                            vec![Command::PlaceClip {
                                clip: clip.id,
                                start: self.cursor,
                                len: clip.len,
                                offset: None,
                            }],
                        );
                        ui.close();
                    }
                }
            });
            probe::identify(&menu.response, &format!("timeline.clips.{}", track.id.0));
        }
        if let Items::Placements(placements) = &selection.items
            && let [(track, p)] = placements.as_slice()
            && let Some((_, clip)) = project.clip(p.clip)
        {
            let (track, p) = (*track, *p);
            if kit::button(ui, "timeline.placement.edit", "Move / resize").clicked() {
                self.edit(
                    handle,
                    epoch,
                    track,
                    clip,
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
                    vec![Command::remove_observed_placement(track, p)],
                );
                ui.close();
            }
        }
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
