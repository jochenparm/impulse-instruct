use std::collections::BTreeSet;

use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Checkbox, TextEdit, Ui};

use super::{kit, line};
use crate::{
    agent::jam,
    command::{At, Author, Refusal, Transaction},
    conductor::{Done, Handle, View},
    model::TrackId,
    ui::probe,
};

#[derive(Default)]
pub(super) struct Hiring {
    pub open: bool,
    pub error: String,
    name: String,
    style: String,
    tracks: BTreeSet<TrackId>,
    // Only a successful hire clears the form; dismissing may happen while editing.
    pending: Option<(Receiver<Result<Done, Refusal>>, bool)>,
}

impl Hiring {
    pub(super) fn poll(&mut self) {
        let Some((reply, hire)) = &self.pending else {
            return;
        };
        match reply.try_recv() {
            Ok(Ok(_)) if *hire => {
                *self = Self::default();
                return;
            }
            Ok(Ok(_)) => self.error.clear(),
            Ok(Err(why)) => self.error = why.to_string(),
            Err(TryRecvError::Disconnected) => self.error = "The conductor stopped".into(),
            Err(TryRecvError::Empty) => return,
        }
        self.pending = None;
    }

    pub(super) fn form(&mut self, ui: &mut Ui, handle: &Handle, view: &View) {
        let project = &view.session.project;
        self.tracks
            .retain(|id| project.track(*id).is_some_and(|t| t.owner.is_none()));
        let mut submit = None;
        ui.add_enabled_ui(self.pending.is_none(), |ui| {
            let field = ui
                .add(
                    TextEdit::singleline(&mut self.name)
                        .hint_text("Player name")
                        .desired_width(f32::INFINITY),
                )
                .accessible_name("Player name");
            probe::identify(&field, "band.hire.name");
            if project.tracks.is_empty() {
                ui.weak("Add a track to hire a player.");
            } else {
                ui.weak("Tracks");
                for track in &project.tracks {
                    let mut give = self.tracks.contains(&track.id);
                    let label = match &track.owner {
                        Some(owner) => format!("{} · {owner}", track.name),
                        None => track.name.clone(),
                    };
                    let r = ui.add_enabled(track.owner.is_none(), Checkbox::new(&mut give, label));
                    probe::identify(&r, &format!("band.hire.track.{}", track.id.0));
                    if r.changed() {
                        if give {
                            self.tracks.insert(track.id);
                        } else {
                            self.tracks.remove(&track.id);
                        }
                    }
                }
            }
            let field = ui
                .add(
                    TextEdit::singleline(&mut self.style)
                        .hint_text("Style (optional)")
                        .desired_width(f32::INFINITY),
                )
                .accessible_name("Player style");
            probe::identify(&field, "band.hire.style");
            let tracks: Vec<_> = self.tracks.iter().copied().collect();
            let style = self.style.trim();
            let checked = jam::hire(
                project,
                &self.name,
                &tracks,
                (!style.is_empty()).then(|| style.to_owned()),
            );
            let go = ui
                .add_enabled_ui(checked.is_ok(), |ui| {
                    kit::button(ui, "band.hire.submit", "Hire")
                })
                .inner;
            match checked {
                Ok(cmds) if go.clicked() => {
                    submit = Some(Transaction {
                        author: Author::User,
                        label: format!("Hire {}", self.name.trim()),
                        at: At::Now,
                        cmds,
                    })
                }
                Err(why) if !self.name.trim().is_empty() || !self.tracks.is_empty() => {
                    line(ui, "band.hire.validation", why);
                }
                _ => {}
            }
        });
        if let Some(tx) = submit {
            self.error.clear();
            self.pending = Some((handle.submit_in(view.epoch(), tx), true));
        }
    }

    pub(super) fn dismiss(&mut self, ui: &mut Ui, handle: &Handle, view: &View, name: &str) {
        let r = ui
            .add_enabled_ui(self.pending.is_none(), |ui| {
                kit::button(ui, &format!("band.agent.{name}.dismiss"), "Dismiss")
            })
            .inner
            .on_hover_text(format!(
                "Return {name}’s tracks to the band and remove their style."
            ));
        if r.clicked()
            && let Some(mut tx) = jam::release(&view.session.project, name)
        {
            tx.author = Author::User;
            tx.label = format!("Dismiss {name}");
            self.error.clear();
            self.pending = Some((handle.submit_in(view.epoch(), tx), false));
        }
    }
}
