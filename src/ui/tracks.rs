use crossbeam_channel::Receiver;
use egui::{RichText, ScrollArea, Ui};

use crate::command::{At, Author, Command, Created, Refusal, Session, Transaction};
use crate::conductor::{Done, Handle};
use crate::model::{ClipId, Project, TrackId};
use crate::ui::{theme, widgets};

/// Only the selection belongs to the window. Project data always comes from the conductor.
#[derive(Default)]
pub(crate) struct Tracks {
    pub track: Option<TrackId>,
    pub clip: Option<ClipId>,
    pending: Option<Receiver<Result<Done, Refusal>>>,
}

impl Tracks {
    pub fn poll_created(&mut self, handle: &Handle) {
        if let Some(reply) = &self.pending
            && let Ok(result) = reply.try_recv()
        {
            if let Ok(done) = result {
                for id in done.created {
                    match id {
                        Created::Track(track) => self.track = Some(track),
                        Created::Scene(_) => {}
                        Created::Clip(clip) => {
                            if let Some((track, _)) = handle.view().session.project.clip(clip) {
                                self.track = Some(track.id);
                                self.clip = Some(clip);
                            }
                        }
                        Created::Insert(_)
                        | Created::Bus(_)
                        | Created::Route(_)
                        | Created::Binding(_) => {}
                    }
                }
            }
            self.pending = None;
        }
    }

    pub fn reconcile(&mut self, session: &Session) {
        let p = &session.project;
        let track = self
            .track
            .and_then(|id| p.track(id))
            .or_else(|| p.tracks.first());
        self.track = track.map(|t| t.id);
        self.clip = track.and_then(|t| {
            self.clip
                .filter(|id| t.clips.iter().any(|c| c.id == *id))
                .or_else(|| session.perf.active.get(&t.id).map(|a| a.clip))
                .or_else(|| t.clips.first().map(|c| c.id))
        });
    }

    fn create(&mut self, handle: &Handle, label: &str, cmd: Command) {
        self.pending = Some(handle.submit(Transaction {
            author: Author::User,
            label: label.to_owned(),
            at: At::Now,
            cmds: vec![cmd],
        }));
    }

    pub fn show(&mut self, ui: &mut Ui, view: &crate::conductor::View, handle: &Handle) {
        let session = &view.session;
        let tick = handle.clock().1.max(0.0) as u64;
        widgets::section_header(ui, "TRACKS");
        if ui.button("+ Track").clicked() {
            self.create(
                handle,
                "Add track",
                Command::AddTrack {
                    name: format!("Track {}", session.project.tracks.len() + 1),
                    role: None,
                },
            );
        }
        ScrollArea::vertical().id_salt("track_list").show(ui, |ui| {
            for track in &session.project.tracks {
                ui.push_id(track.id, |ui| {
                    let row = ui.selectable_label(self.track == Some(track.id), &track.name);
                    if row.clicked() {
                        self.pending = None;
                        self.track = Some(track.id);
                        self.reconcile(session);
                    }
                    row.context_menu(|ui| {
                        if ui.button("Remove track").clicked() {
                            handle.user("Remove track", Command::RemoveTrack { track: track.id });
                            ui.close();
                        }
                    });
                    if self.track != Some(track.id) {
                        return;
                    }
                    ui.indent("clips", |ui| {
                        for clip in &track.clips {
                            let active = view
                                .active_at(track.id, tick)
                                .is_some_and(|a| a.clip == clip.id);
                            ui.horizontal(|ui| {
                                let action = if active { "Stop" } else { "Launch" };
                                if ui
                                    .small_button(action)
                                    .on_hover_text(format!("{action} {}", clip.name))
                                    .clicked()
                                {
                                    if active {
                                        handle.user(
                                            "Stop clip",
                                            Command::StopClip { track: track.id },
                                        );
                                    } else {
                                        handle.user(
                                            "Launch clip",
                                            Command::LaunchClip { clip: clip.id },
                                        );
                                    }
                                }
                                let row =
                                    ui.selectable_label(self.clip == Some(clip.id), &clip.name);
                                if row.clicked() {
                                    self.pending = None;
                                    self.clip = Some(clip.id);
                                }
                                row.context_menu(|ui| {
                                    if ui.button("Remove clip").clicked() {
                                        handle.user(
                                            "Remove clip",
                                            Command::RemoveClip { clip: clip.id },
                                        );
                                        ui.close();
                                    }
                                });
                            });
                        }
                        if ui.small_button("+ Clip").clicked() {
                            self.create(
                                handle,
                                "Add clip",
                                Command::AddClip {
                                    track: track.id,
                                    name: None,
                                    bars: None,
                                    notes: None,
                                    launch: Some(true),
                                },
                            );
                        }
                    });
                    ui.separator();
                });
            }
        });
    }

    pub fn editor(&self, ui: &mut Ui, p: &Project) {
        let hint = if p.tracks.is_empty() {
            "Add a track to start a clip."
        } else {
            "Add a clip to edit its notes."
        };
        ui.label(RichText::new(hint).color(theme::SMOKE));
    }
}
