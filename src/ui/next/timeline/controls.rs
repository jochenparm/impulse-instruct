use super::*;
use crate::model::{MeterChange, TempoChange, tempo};
use egui::{
    DragValue, PopupCloseBehavior,
    containers::menu::{MenuConfig, SubMenuButton},
};

pub(super) struct MapEditor {
    epoch: u64,
    tempo_bar: u32,
    exact_tick: Option<u32>,
    tempo: Option<Draft<TempoChange>>,
    meter_bar: u32,
    meter: Option<Draft<MeterChange>>,
}

impl Default for MapEditor {
    fn default() -> Self {
        Self {
            epoch: 0,
            tempo_bar: 2,
            exact_tick: None,
            tempo: None,
            meter_bar: 2,
            meter: None,
        }
    }
}

/// Keep uncommitted input while the selected point still has the value the user saw.
struct Draft<T> {
    observed: T,
    exists: bool,
    edited: T,
}

impl<T: Copy + PartialEq> Draft<T> {
    fn at(slot: &mut Option<Self>, observed: T, exists: bool) -> &mut T {
        if slot
            .as_ref()
            .is_none_or(|d| d.observed != observed || d.exists != exists)
        {
            *slot = Some(Self {
                observed,
                exists,
                edited: observed,
            });
        }
        &mut slot.as_mut().unwrap().edited
    }
}

fn last_timeline_bar(meter: Meter<'_>) -> u32 {
    u32::try_from(meter.bar_of(u64::from(u32::MAX)) + 1).unwrap_or(u32::MAX)
}

fn tempo_point(project: &Project, tick: u32) -> Option<TempoChange> {
    let i = project.tempo_changes.partition_point(|p| p.tick < tick);
    project
        .tempo_changes
        .get(i)
        .copied()
        .filter(|p| p.tick == tick)
}

/// A ramp edits the interval from the preceding point, or from the initial tempo.
/// A step only edits its endpoint.
fn ramp_start(project: &Project, tick: u32, ramp: bool) -> Option<(u32, f64)> {
    ramp.then(|| {
        let i = project.tempo_changes.partition_point(|p| p.tick < tick);
        project.tempo_changes[..i]
            .last()
            .map_or((0, project.tempo.bpm), |p| (p.tick, p.bpm))
    })
}

fn meter_point(project: &Project, bar: u32) -> Option<MeterChange> {
    let i = project.meter_changes.partition_point(|p| p.bar < bar);
    project
        .meter_changes
        .get(i)
        .copied()
        .filter(|p| p.bar == bar)
}

pub(super) struct LoopDraft {
    saved: Option<LoopRegion>,
    region: LoopRegion,
}

impl Timeline {
    pub(super) fn add_track(
        &mut self,
        frame: &LaneFrame<'_>,
        window: &WindowState,
        selection: &EditSelection,
    ) {
        let project = frame.project;
        self.cancel_track_focus();
        self.message.clear();
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: "Add track".into(),
            cmds: vec![Command::AddTrack {
                name: format!("Track {}", project.tracks.len() + 1),
                role: None,
            }],
        };
        let len = project.tracks.len();
        let reply = frame.handle.submit_checked(
            frame.view.epoch(),
            tx,
            "The number of tracks changed",
            move |p| p.tracks.len() == len,
        );
        self.added_track = Some(TrackAddition {
            selection: selection.clone(),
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
            || !selection.unchanged_since(&add.selection)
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
            window.detail |= track_drop::select_created(done, &view.session.project, selection);
        }
        self.added_track = None;
    }

    pub(in crate::ui::next) fn toolbar(
        &mut self,
        ui: &mut Ui,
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
        if self.map.epoch != view.epoch() {
            self.map = MapEditor {
                epoch: view.epoch(),
                ..Default::default()
            };
        }
        let size = vec2(ui.available_size_before_wrap().x, BUTTON_HEIGHT);
        let layout = egui::Layout::left_to_right(egui::Align::Center);
        ui.allocate_ui_with_layout(size, layout, |ui| {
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
            if ui.available_width() > TIMELINE_TOOLS_WIDTH {
                ui.weak("Snap");
            }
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
            if kit::icon_button(
                ui,
                "timeline.automation",
                "Show or hide automation (A)",
                kit::icon::Icon::Automation,
                self.automation.any(project),
            )
            .clicked()
            {
                self.toggle_automation(project);
            }
            let form = egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
            let arrange = egui::containers::menu::MenuButton::new("Arrange").config(form);
            let (menu, _) = arrange.ui(ui, |ui| {
                let last_bar = last_timeline_bar(project.meter());
                ui.set_min_width(TIMELINE_LABEL_WIDTH);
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
                let form =
                    MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside);
                let (tempo, _) =
                    SubMenuButton::new("Tempo changes")
                        .config(form.clone())
                        .ui(ui, |ui| {
                            ui.push_id(view.epoch(), |ui| {
                                self.tempo_menu(ui, handle, project, last_bar)
                            })
                        });
                probe::identify(&tempo, "timeline.tempo");
                let (meter, _) = SubMenuButton::new("Meter changes")
                    .config(form)
                    .ui(ui, |ui| {
                        ui.push_id(view.epoch(), |ui| {
                            self.meter_menu(ui, handle, project, last_bar)
                        })
                    });
                probe::identify(&meter, "timeline.meter");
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
            self.punch_controls(ui, handle, view, project);
        });
    }

    fn tempo_menu(&mut self, ui: &mut Ui, handle: &Handle, project: &Project, last_bar: u32) {
        let meter = project.meter();
        if self
            .map
            .exact_tick
            .is_some_and(|tick| tempo_point(project, tick).is_none())
        {
            self.map.exact_tick = None;
        }
        let bar = &mut self.map.tempo_bar;
        let tick = if let Some(tick) = self.map.exact_tick {
            ui.label(format!(
                "At {} · tick {tick}",
                meter.position(u64::from(tick))
            ));
            if kit::button(ui, "timeline.tempo.choose_bar", "Choose another bar").clicked() {
                self.map.exact_tick = None;
            }
            tick
        } else {
            *bar = (*bar).clamp(2, last_bar);
            field(
                ui,
                "timeline.tempo.bar",
                "From bar",
                DragValue::new(bar).range(2..=last_bar),
            );
            // last_bar is the last bar line representable by a tempo change's u32 tick.
            meter.tick_of_bar(u64::from(*bar - 1)) as u32
        };
        let from_bar = self.map.exact_tick.is_none().then_some(*bar);
        self.tempo_form(ui, handle, project, tick, from_bar);
        for &point in &project.tempo_changes {
            ui.horizontal(|ui| {
                let edit = kit::button(
                    ui,
                    &format!("timeline.tempo.edit.{}", point.tick),
                    &format!(
                        "Edit {:.1} BPM at {}",
                        point.bpm,
                        meter.position(u64::from(point.tick))
                    ),
                );
                if kit::clicked_on(&edit, (self.map.epoch, point)) {
                    self.map.exact_tick = Some(point.tick);
                    self.map.tempo_bar = (meter.bar_of(u64::from(point.tick)) + 1) as u32;
                    self.map.tempo = None;
                }
                let remove = kit::button(
                    ui,
                    &format!("timeline.tempo.remove.{}", point.tick),
                    "Remove",
                )
                .accessible_name(format!(
                    "Remove {:.1} BPM at tick {}",
                    point.bpm, point.tick
                ));
                let start = ramp_start(project, point.tick, point.ramp);
                if kit::clicked_on(&remove, (self.map.epoch, point, start)) {
                    self.map_command(
                        handle,
                        "Remove tempo change",
                        Command::SetTempoChange {
                            tick: point.tick,
                            bpm: None,
                            ramp: None,
                        },
                        move |p| {
                            tempo_point(p, point.tick) == Some(point)
                                && ramp_start(p, point.tick, point.ramp) == start
                        },
                    );
                    ui.close();
                }
            });
        }
    }

    pub(super) fn tempo_marker_editor(
        &mut self,
        response: &Response,
        point: TempoChange,
        project: &Project,
        handle: &Handle,
    ) {
        let clicked = kit::clicked_on(response, (self.map.epoch, point));
        if clicked {
            self.map.tempo = None;
        }
        // A replaced project or changed point no longer owns this popup.
        let id = response
            .id
            .with((self.map.epoch, point.bpm.to_bits(), point.ramp));
        egui::Popup::from_response(response)
            .id(id)
            .open_memory(clicked.then_some(egui::SetOpenCommand::Toggle))
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.label(format!(
                    "Tempo at {}",
                    project.meter().position(u64::from(point.tick))
                ));
                self.tempo_form(ui, handle, project, point.tick, None);
            });
    }

    fn tempo_form(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        project: &Project,
        tick: u32,
        from_bar: Option<u32>,
    ) {
        let observed = tempo_point(project, tick);
        let source = observed.unwrap_or_else(|| TempoChange {
            tick,
            bpm: tempo::tempo_at(&project.tempo_changes, project.tempo.bpm, f64::from(tick)),
            ramp: false,
        });
        let draft = Draft::at(&mut self.map.tempo, source, observed.is_some());
        field(
            ui,
            "timeline.tempo.bpm",
            "BPM",
            DragValue::new(&mut draft.bpm)
                .range(20.0..=400.0)
                .speed(0.25)
                // DragValue parses its displayed text again on blur.
                .custom_formatter(|bpm, _| bpm.to_string()),
        );
        let ramp = ui.checkbox(&mut draft.ramp, "Ramp from previous tempo");
        probe::identify(&ramp, "timeline.tempo.ramp");
        let draft = *draft;
        let set = kit::button(ui, "timeline.tempo.set", "Set tempo change");
        let edits_ramp = source.ramp || draft.ramp;
        let start = ramp_start(project, tick, edits_ramp);
        if kit::clicked_on(&set, (self.map.epoch, from_bar, observed, draft, start)) {
            self.map_command(
                handle,
                "Set tempo change",
                Command::SetTempoChange {
                    tick,
                    bpm: Some(draft.bpm),
                    ramp: Some(draft.ramp),
                },
                move |p| {
                    tempo_point(p, tick) == observed
                        && ramp_start(p, tick, edits_ramp) == start
                        && tempo::tempo_at(&p.tempo_changes, p.tempo.bpm, f64::from(tick))
                            == source.bpm
                        && from_bar.is_none_or(|bar| {
                            p.meter().tick_of_bar(u64::from(bar - 1)) == u64::from(tick)
                        })
                },
            );
            ui.close();
        }
    }

    fn meter_menu(&mut self, ui: &mut Ui, handle: &Handle, project: &Project, last_bar: u32) {
        self.map.meter_bar = self.map.meter_bar.clamp(2, last_bar);
        field(
            ui,
            "timeline.meter.bar",
            "From bar",
            DragValue::new(&mut self.map.meter_bar).range(2..=last_bar),
        );
        let bar = self.map.meter_bar;
        let observed = meter_point(project, bar);
        let meter = project.meter();
        let (num, den) = meter.signature_at(meter.tick_of_bar(u64::from(bar - 1)));
        let draft = Draft::at(
            &mut self.map.meter,
            MeterChange { bar, num, den },
            observed.is_some(),
        );
        field(
            ui,
            "timeline.meter.num",
            "Numerator",
            DragValue::new(&mut draft.num).range(1..=32),
        );
        let denominator = egui::CollapsingHeader::new(format!("Denominator   {}", draft.den))
            .id_salt("timeline.meter.den")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for value in [1, 2, 4, 8, 16] {
                        let choice = ui.selectable_value(&mut draft.den, value, value.to_string());
                        probe::identify(&choice, &format!("timeline.meter.den.{value}"));
                    }
                });
            });
        probe::identify(&denominator.header_response, "timeline.meter.den");
        let draft = *draft;
        let set = kit::button(ui, "timeline.meter.set", "Set meter change");
        if kit::clicked_on(&set, (self.map.epoch, observed, draft)) {
            self.map_command(
                handle,
                "Set meter change",
                Command::SetMeterChange {
                    bar,
                    num: Some(draft.num),
                    den: Some(draft.den),
                },
                move |p| {
                    let meter = p.meter();
                    meter_point(p, bar) == observed
                        && meter.signature_at(meter.tick_of_bar(u64::from(bar - 1))) == (num, den)
                },
            );
            ui.close();
        }
        for &p in &project.meter_changes {
            let remove = kit::button(
                ui,
                &format!("timeline.meter.remove.{}", p.bar),
                &format!("Remove {}/{} at bar {}", p.num, p.den, p.bar),
            );
            if kit::clicked_on(&remove, (self.map.epoch, p)) {
                self.map_command(
                    handle,
                    "Remove meter change",
                    Command::SetMeterChange {
                        bar: p.bar,
                        num: None,
                        den: None,
                    },
                    move |project| meter_point(project, p.bar) == Some(p),
                );
                ui.close();
            }
        }
    }

    fn map_command(
        &mut self,
        handle: &Handle,
        label: &'static str,
        command: Command,
        matches: impl Fn(&Project) -> bool + Send + 'static,
    ) {
        self.message.clear();
        self.changes.push(handle.submit_checked(
            self.map.epoch,
            Transaction {
                author: Author::User,
                at: At::Now,
                label: label.into(),
                cmds: vec![command],
            },
            "The tempo or meter map changed before the edit.",
            matches,
        ));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::Session, conductor};
    use std::time::Duration;

    #[test]
    fn changing_the_ramp_start_cancels_both_a_held_and_a_delivered_edit() {
        let earlier = TempoChange {
            tick: 11520,
            bpm: 180.0,
            ramp: false,
        };
        let end = TempoChange {
            tick: 15360,
            bpm: 120.0,
            ramp: false,
        };
        for stale_frame in [false, true] {
            let mut session = Session::default();
            session.project.tempo.bpm = 60.0;
            session.project.tempo_changes = vec![earlier, end];
            let (handle, _clock, _) = conductor::spawn(session, Box::new(|_| true));
            let before = handle.view();
            let mut timeline = Timeline::default();
            timeline.map.epoch = before.epoch();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut draw = |view: &View, events| {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        timeline.tempo_form(ui, &handle, &view.session.project, end.tick, None);
                    },
                );
                out.textures_delta.clear();
                out.platform_output.accesskit_update.unwrap()
            };
            let tree = draw(&before, vec![]);
            let pointer = |id, pressed| {
                let node = &tree
                    .nodes
                    .iter()
                    .find(|(_, n)| n.author_id() == Some(id))
                    .unwrap()
                    .1;
                let r = node.bounds().unwrap();
                let pos = pos2((r.x0 + r.x1) as f32 * 0.5, (r.y0 + r.y1) as f32 * 0.5);
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]
            };
            draw(&before, pointer("timeline.tempo.ramp", true));
            draw(&before, pointer("timeline.tempo.ramp", false));
            draw(&before, vec![]);
            draw(&before, pointer("timeline.tempo.set", true));
            let wait = Duration::from_secs(2);
            handle
                .submit(Transaction {
                    at: At::Now,
                    author: Author::Api,
                    label: "Remove the previous tempo point".into(),
                    cmds: vec![Command::SetTempoChange {
                        tick: earlier.tick,
                        bpm: None,
                        ramp: None,
                    }],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
            let current = handle.view();
            draw(
                if stale_frame { &before } else { &current },
                pointer("timeline.tempo.set", false),
            );
            if stale_frame {
                // The old frame sent the command. The conductor sees the missing point.
                assert!(
                    timeline
                        .changes
                        .pop()
                        .unwrap()
                        .recv_timeout(wait)
                        .unwrap()
                        .is_err()
                );
            } else {
                assert!(timeline.changes.is_empty());
            }
            assert_eq!(handle.view().session.project.tempo_changes, [end]);
            assert_eq!(handle.view().history_cursor, current.history_cursor);
        }
    }
}
