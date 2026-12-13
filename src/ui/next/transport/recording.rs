//! The musician's recording controls. Arm switches monitor even while stopped.
use crate::{
    command::{At, Author, Command, Refusal, Transaction},
    conductor::{Done, Handle, View},
    library::Destination,
    model::{Arming, PPQ, RecordInput, SceneId, ScenePass, TimelinePass, TimelineRecord, TrackId},
    ui::{
        next::{
            kit::{self, icon::Icon, shortcuts::RECORD},
            selection::{Cursor, EditSelection, Origin},
            state, tokens as t,
        },
        probe,
    },
};
use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Popup, PopupCloseBehavior, Stroke, StrokeKind, Ui, Vec2};
use std::sync::Arc;

#[derive(Default)]
pub(in crate::ui::next) struct Bar {
    pending: Option<Receiver<Result<Done, Refusal>>>,
    notice: Option<String>,
    timeline_hint: bool,
    input: Option<Destination>,
}

// The row and track numbers can be reused after a history move. A late stop
// must also belong to the same pass, even if all of its slots are unchanged.
#[derive(Clone)]
struct Target {
    scene: Option<(SceneId, Arc<()>)>,
    armed: Vec<(Destination, Option<Arc<crate::model::Clip>>)>,
    single: Option<TrackId>,
    arming: Arming,
    automation: Option<crate::model::AutomationArm>,
    pass: Option<Arc<ScenePass>>,
    timeline: Option<Arc<TimelinePass>>,
    range: Option<(crate::model::LoopRegion, bool)>,
    lanes: Vec<Arc<crate::model::Track>>,
}

impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        fn same<T>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        self.single == other.single
            && self.arming == other.arming
            && self.automation == other.automation
            && same(self.pass.as_ref(), other.pass.as_ref())
            && same(self.timeline.as_ref(), other.timeline.as_ref())
            && self.range == other.range
            && self.lanes.len() == other.lanes.len()
            && self
                .lanes
                .iter()
                .zip(&other.lanes)
                .all(|(a, b)| a.timeline == b.timeline)
            && same(
                self.scene.as_ref().map(|(_, a)| a),
                other.scene.as_ref().map(|(_, a)| a),
            )
            && self.armed.len() == other.armed.len()
            && self
                .armed
                .iter()
                .zip(&other.armed)
                .all(|((t, a), (u, b))| t == u && same(a.as_ref(), b.as_ref()))
    }
}

impl Target {
    fn from_view(view: &View, scene: Option<SceneId>) -> Self {
        let project = &view.session.project;
        let perf = &view.session.perf;
        let row = scene.and_then(|id| project.scene(id));
        let armed = project
            .tracks
            .iter()
            .filter(|t| perf.armed(t.id))
            .map(|t| {
                let clip = row
                    .and_then(|s| s.clips.get(&t.id))
                    .and_then(|id| t.clips.iter().find(|c| c.id == *id))
                    .cloned();
                (Destination::new(t), clip)
            })
            .collect();
        Self {
            scene: row.map(|s| (s.id, s.allocation.clone())),
            armed,
            single: perf.record,
            arming: perf.arming.clone(),
            automation: perf.automation_arm,
            pass: perf.scene_pass.clone(),
            timeline: perf.timeline_pass.clone(),
            range: project.loop_region.map(|r| (r, project.loop_disabled)),
            lanes: project
                .tracks
                .iter()
                .filter(|t| perf.armed(t.id))
                .cloned()
                .collect(),
        }
    }
}

fn record_button(ui: &mut Ui, timeline: bool, active: bool, enabled: bool) -> egui::Response {
    let (id, name) = if timeline {
        ("transport.record_timeline", "Record on the Timeline")
    } else {
        ("transport.record_scene", "Record in Scenes")
    };
    let name = if active { "Finish recording" } else { name };
    let button = ui
        .add_enabled_ui(enabled, |ui| {
            kit::selection(ui, id, name, "".into(), active)
        })
        .inner
        .on_hover_text(name);
    let center = button.rect.center();
    let color = if enabled {
        t::METER_CLIP
    } else {
        t::TEXT_MUTED
    };
    if !timeline {
        ui.painter().rect_stroke(
            egui::Rect::from_center_size(center, Vec2::splat(t::ICON_SIZE)),
            t::RADIUS_MARKER,
            Stroke::new(t::STROKE_WIDTH, color),
            StrokeKind::Inside,
        );
    }
    ui.painter().circle_filled(
        center,
        if timeline { t::SPACE_SM } else { t::SPACE_XS },
        color,
    );
    button
}

impl Bar {
    fn submit(&mut self, handle: &Handle, view: &View, target: Target, cmd: Command) {
        let tx = Transaction {
            author: Author::User,
            label: "Recording".into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        let owner = handle.clone();
        let scene = target.scene.as_ref().map(|(id, _)| *id);
        self.pending = Some(handle.submit_checked(
            view.epoch(),
            tx,
            "The recording selection changed",
            move |p| {
                target.armed.iter().all(|(t, _)| t.matches(p))
                    && Target::from_view(&owner.view(), scene) == target
            },
        ));
    }

    pub(in crate::ui::next) fn show(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        view: &View,
        selection: &EditSelection,
        (page, options): (state::View, TimelineRecord),
    ) {
        let mut notify = false;
        if let Some(message) = handle.shared().recording.take_notice() {
            self.notice = Some(message);
            notify = true;
        }
        if let Some(reply) = self.pending.take() {
            match reply.try_recv() {
                Ok(Ok(_)) => (),
                Err(TryRecvError::Empty) => self.pending = Some(reply),
                result => {
                    self.notice = Some(match result {
                        Ok(Err(err)) => err.to_string(),
                        _ => "The recording control is no longer available".into(),
                    });
                    notify = true;
                }
            }
        }
        let perf = &view.session.perf;
        let scene = match (selection.cursor, selection.origin) {
            (Some(Cursor::Scene(_, id)), _) | (_, Some(Origin::Scene(id))) => Some(id),
            _ => None,
        };
        let recording = perf.scene_pass.is_some() || perf.timeline_pass.is_some();
        let target = Target::from_view(view, scene);
        let timeline = Target::from_view(view, None);
        let dot = record_button(
            ui,
            true,
            perf.timeline_pass.is_some(),
            perf.scene_pass.is_none(),
        );
        let slot = record_button(
            ui,
            false,
            perf.scene_pass.is_some(),
            perf.timeline_pass.is_none(),
        );
        let armed = perf.automation_arm.is_some();
        let arm = kit::icon_button(
            ui,
            "transport.arm_automation",
            "Arm automation",
            Icon::Automation,
            armed,
        )
        .on_hover_text("Write enabled Write, Touch and Latch lanes during Timeline playback");
        if kit::clicked_on(&arm, (timeline.clone(), options)) && self.pending.is_none() {
            self.submit(
                handle,
                view,
                timeline.clone(),
                Command::ArmAutomation {
                    armed: !armed,
                    punch_in: options.punch_in,
                    punch_out: options.punch_out,
                },
            );
        }
        // A click on an empty slot opens its assignment menu. Shift+F9 is
        // meaningful there, but other popups own their keyboard input.
        let in_slot = match selection.cursor {
            Some(Cursor::Scene(track, scene)) => Popup::is_id_open(
                ui.ctx(),
                super::super::scenes::slot_menu(view.epoch(), track, scene),
            ),
            _ => false,
        };
        let hotkey = ui.is_enabled()
            && matches!(page, state::View::Scenes | state::View::Timeline)
            && (!Popup::is_any_open(ui.ctx()) || in_slot)
            && !ui.ctx().text_edit_focused()
            && ui.memory(|m| m.top_modal_layer().is_none())
            && ui.input_mut(|i| RECORD.consume_exact(i));
        let timeline_click = kit::clicked_on(&dot, (view.epoch(), timeline.clone(), options));
        let scene_click = kit::clicked_on(&slot, (view.epoch(), target.clone()));
        if (timeline_click || scene_click || hotkey) && self.pending.is_none() {
            self.timeline_hint = timeline_click
                || (hotkey
                    && (perf.timeline_pass.is_some()
                        || (!recording && page == state::View::Timeline)));
            Popup::close_all(ui.ctx());
            if !perf.has_armed() {
                self.notice = None;
                notify = true;
            } else if self.timeline_hint {
                self.submit(
                    handle,
                    view,
                    timeline,
                    Command::RecordTimeline {
                        start: (!recording).then_some(options),
                    },
                );
            } else if !recording && target.scene.is_none() {
                self.notice = Some("Choose a slot in Scenes to record into".into());
                notify = true;
            } else {
                self.submit(
                    handle,
                    view,
                    target.clone(),
                    Command::RecordScene {
                        scene: scene.filter(|_| !recording),
                    },
                );
            }
        }
        let popup = Popup::from_response(if self.timeline_hint { &dot } else { &slot })
            .open_memory(notify.then_some(egui::SetOpenCommand::Bool(true)));
        let hint = popup.show(|ui| {
            ui.set_max_width(t::BROWSER_WIDTH);
            let title = self.notice.as_deref().unwrap_or("Nothing is armed");
            probe::identify(&ui.strong(title), "transport.record_notice");
            if self.notice.is_some() || perf.has_armed() {
                return;
            }
            ui.label(if self.timeline_hint { "Arm a track, then press Shift+F9 to record at the playhead." } else {"Arm a track on its mixer strip, then press Shift+F9 to record in the selected scene."});
            if let Some(t) = selection
                .focused_track()
                .and_then(|id| view.session.project.track(id))
                .filter(|t| t.is_midi())
            {
                let arm = kit::track_chip(
                    ui,
                    "transport.record_arm",
                    &format!("Arm {}",t.name),
                    t::METER_CLIP,
                    false,
                );
                if kit::clicked_on(&arm, (view.epoch(), Destination::new(t))) {
                    self.pending = Some(arm_track(handle, view, t, true));
                    ui.close();
                }
            }
        });
        ui.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("record.arm_hint"),
                hint.is_some() && self.notice.is_none() && !perf.has_armed(),
            )
        });
        let settings = kit::icon_action(
            ui,
            "transport.record_settings",
            "Recording settings",
            Icon::Collapse,
        );
        let open = Popup::menu(&settings)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(t::BROWSER_WIDTH);
                ui.strong("Recording");
                ui.add_enabled_ui(!perf.recording() && self.pending.is_none(), |ui| {
                    self.settings(ui, handle, view, &target);
                });
            });
        if open.is_none() {
            self.input = None;
        }
    }

    fn settings(&mut self, ui: &mut Ui, handle: &Handle, view: &View, target: &Target) {
        let perf = &view.session.perf;
        let mut settings = perf.arming.settings;
        ui.horizontal(|ui| {
            ui.label("Quantize input");
            for (note, grid) in [
                ("Off", None),
                ("1/4", Some(PPQ)),
                ("1/8", Some(PPQ / 2)),
                ("1/16", Some(PPQ / 4)),
                ("1/32", Some(PPQ / 8)),
            ] {
                let id = format!("record.grid.{}", grid.unwrap_or(0));
                if kit::pill(ui, &id, note, settings.grid == grid).clicked() {
                    settings.grid = grid;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Scenes");
            for (name, replace) in [("Overdub", false), ("Replace", true)] {
                if kit::pill(
                    ui,
                    &format!("record.{}", name.to_lowercase()),
                    name,
                    settings.replace == replace,
                )
                .clicked()
                {
                    settings.replace = replace;
                }
            }
        });
        if settings != perf.arming.settings {
            self.submit(
                handle,
                view,
                target.clone(),
                Command::SetRecordSettings { settings },
            );
        }
        ui.separator();
        ui.strong("MIDI inputs");
        let routing = handle.shared().routing();
        let ports = routing
            .ports
            .iter()
            .filter(|p| p.input)
            .map(|p| p.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        // The popup starts at its previous height. Let the input list grow
        // when a track opens, even if it originally had only one row.
        let room = (ui.ctx().content_rect().bottom() - ui.cursor().top() - t::SPACE_LG)
            .clamp(t::BUTTON_HEIGHT, t::DETAIL_HEIGHT);
        egui::ScrollArea::vertical()
            .min_scrolled_height(room)
            .max_height(room)
            .show(ui, |ui| {
                for track in view.session.project.midi_tracks() {
                    let id = track.id;
                    let current = perf.arming.input(id);
                    let owner = Destination::new(track);
                    let expanded = self.input.as_ref() == Some(&owner);
                    ui.horizontal(|ui| {
                        let armed = perf.armed(id);
                        let arm = kit::icon_button(
                            ui,
                            &format!("record.arm.{}", id.0),
                            &format!("Arm {}", track.name),
                            Icon::Arm,
                            armed,
                        );
                        if kit::clicked_on(&arm, (view.epoch(), Destination::new(track), armed)) {
                            self.pending = Some(arm_track(handle, view, track, !armed));
                        }
                        ui.add_sized(
                            [t::SCENE_LABEL_WIDTH, t::BUTTON_HEIGHT],
                            egui::Label::new(&track.name).truncate(),
                        )
                        .on_hover_text(&track.name);
                        let label = input_name(current);
                        let picker = ui
                            .add_sized(
                                [t::SCENE_TRACK_WIDTH, t::BUTTON_HEIGHT],
                                egui::Button::new(label).selected(expanded).truncate(),
                            )
                            .accessible_name(format!("Input for {} · {label}", track.name))
                            .on_hover_text(label);
                        probe::identify(&picker, &format!("record.input.{}", id.0));
                        if kit::clicked_on(&picker, (view.epoch(), owner.clone(), expanded)) {
                            self.input = (!expanded).then(|| owner.clone());
                        }
                    });
                    if expanded {
                        let options = [RecordInput::Free, RecordInput::Routed].into_iter().chain(
                            ports.iter().map(|name| RecordInput::Port {
                                name: (*name).to_owned(),
                            }),
                        );
                        for input in options {
                            let name = input_name(&input);
                            let row = ui
                                .add(egui::Button::selectable(*current == input, name).truncate())
                                .on_hover_text(name);
                            let key = match &input {
                                RecordInput::Free => "free",
                                RecordInput::Routed => "routed",
                                RecordInput::Port { name } => name.as_str(),
                            };
                            probe::identify(&row, &format!("record.source.{}.{key}", id.0));
                            if kit::clicked_on(&row, (view.epoch(), owner.clone(), input.clone())) {
                                self.input = None;
                                let tx = Transaction {
                                    author: Author::User,
                                    label: "Choose recording input".into(),
                                    at: At::Now,
                                    cmds: vec![Command::SetRecordInput { track: id, input }],
                                };
                                self.pending = Some(handle.submit_checked(
                                    view.epoch(),
                                    tx,
                                    "The input track changed",
                                    move |p| owner.matches(p),
                                ));
                                break;
                            }
                        }
                    }
                }
            });
    }
}

pub(in crate::ui::next) fn input_name(input: &RecordInput) -> &str {
    match input {
        RecordInput::Free => "Free inputs",
        RecordInput::Routed => "Routed",
        RecordInput::Port { name } => name,
    }
}

fn arm_track(
    handle: &Handle,
    view: &View,
    track: &crate::model::Track,
    armed: bool,
) -> Receiver<Result<Done, Refusal>> {
    let owner = Destination::new(track);
    let id = track.id;
    let tx = Transaction {
        author: Author::User,
        label: "Arm recording".into(),
        at: At::Now,
        cmds: vec![Command::ArmTrack { track: id, armed }],
    };
    handle.submit_checked(view.epoch(), tx, "The recording track changed", move |p| {
        owner.matches(p)
    })
}
