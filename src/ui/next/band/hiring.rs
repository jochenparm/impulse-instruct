use std::collections::BTreeSet;

use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Checkbox, TextEdit, Ui};

use super::{kit, line};
use crate::{
    agent::jam,
    command::{At, Author, Refusal, Transaction},
    conductor::{Done, Handle, View},
    model::{Project, TrackId},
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

/// Only the assignments and style this action can overwrite must still match
/// the frame the user acted on. The conductor checks them before the edit.
fn submit(
    handle: &Handle,
    view: &View,
    name: &str,
    needs_free: BTreeSet<TrackId>,
    tx: Transaction,
) -> Receiver<Result<Done, Refusal>> {
    let name = name.trim().to_owned();
    let owned = |p: &Project, name: &str| BTreeSet::from_iter(jam::tracks_of(p, name));
    let before = owned(&view.session.project, &name);
    let style = view.session.project.styles.get(&name).cloned();
    handle.submit_checked(
        view.epoch(),
        tx,
        "The player's tracks or style changed. Check the band before trying again.",
        move |p| {
            p.styles.get(&name) == style.as_ref()
                && owned(p, &name) == before
                && needs_free
                    .iter()
                    .all(|id| p.track(*id).is_some_and(|t| t.owner.is_none()))
        },
    )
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
        let mut transaction = None;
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
                    transaction = Some(Transaction {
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
        if let Some(tx) = transaction {
            self.error.clear();
            self.pending = Some((
                submit(handle, view, &self.name, self.tracks.clone(), tx),
                true,
            ));
        }
    }

    pub(super) fn dismiss(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        view: &View,
        name: &str,
        compact: bool,
    ) {
        let id = format!("band.agent.{name}.dismiss");
        let r = ui
            .add_enabled_ui(self.pending.is_none(), |ui| {
                if compact {
                    kit::icon_action(ui, &id, "Dismiss", kit::icon::Icon::Dismiss)
                } else {
                    kit::button(ui, &id, "Dismiss")
                }
            })
            .inner
            .on_hover_text(format!(
                "Dismiss {name}, return their tracks to the band and remove their style."
            ));
        if r.clicked()
            && let Some(mut tx) = jam::release(&view.session.project, name)
        {
            tx.author = Author::User;
            tx.label = format!("Dismiss {name}");
            self.error.clear();
            self.pending = Some((submit(handle, view, name, BTreeSet::new(), tx), false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{Command, Session},
        conductor,
    };
    const KEYS: TrackId = TrackId(0);
    const BASS: TrackId = TrackId(1);

    fn tx(cmds: Vec<Command>) -> Transaction {
        Transaction {
            author: Author::User,
            label: "Band edit".into(),
            at: At::Now,
            cmds,
        }
    }
    fn owner(track: TrackId, name: Option<&str>) -> Command {
        Command::SetOwner {
            track,
            owner: name.map(str::to_owned),
        }
    }
    fn style(player: &str, value: &str) -> Command {
        Command::SetStyle {
            player: player.into(),
            style: Some(value.into()),
        }
    }
    fn apply(h: &Handle, cmds: Vec<Command>) {
        h.submit(tx(cmds)).recv().unwrap().unwrap();
    }
    fn tracks(h: &Handle) {
        apply(
            h,
            ["Keys", "Bass"]
                .map(|name| Command::AddTrack {
                    name: name.into(),
                    role: None,
                })
                .into(),
        );
    }
    fn hire(h: &Handle, frame: &View) -> Result<Done, Refusal> {
        let cmds = jam::hire(
            &frame.session.project,
            "Ada",
            &[KEYS],
            Some("Legato".into()),
        )
        .unwrap();
        submit(h, frame, "Ada", BTreeSet::from([KEYS]), tx(cmds))
            .recv()
            .unwrap()
    }
    fn dismiss(h: &Handle, frame: &View) -> Result<Done, Refusal> {
        let mut release = jam::release(&frame.session.project, "Ada").unwrap();
        release.author = Author::User;
        submit(h, frame, "Ada", BTreeSet::new(), release)
            .recv()
            .unwrap()
    }

    #[test]
    fn stale_hire_preserves_the_claimed_track_name_and_style() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        tracks(&h);
        let frame = h.view();
        apply(&h, vec![owner(KEYS, Some("Lin"))]);
        assert!(hire(&h, &frame).is_err());
        assert_eq!(
            h.view()
                .session
                .project
                .track(KEYS)
                .unwrap()
                .owner
                .as_deref(),
            Some("Lin")
        );
        apply(&h, vec![owner(KEYS, None), owner(BASS, Some("Ada"))]);
        assert!(hire(&h, &frame).is_err());
        apply(&h, vec![owner(BASS, None), style("Ada", "Staccato")]);
        assert!(hire(&h, &frame).is_err());
        assert_eq!(h.view().session.project.styles["Ada"], "Staccato");

        let frame = h.view();
        apply(&h, vec![owner(BASS, Some("Lin")), style("Lin", "Swing")]);
        assert!(hire(&h, &frame).is_ok());
        assert_eq!(
            h.view()
                .session
                .project
                .track(KEYS)
                .unwrap()
                .owner
                .as_deref(),
            Some("Ada")
        );
    }

    #[test]
    fn stale_dismiss_preserves_reassigned_tracks_new_parts_and_changed_style() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        tracks(&h);
        apply(&h, vec![owner(KEYS, Some("Ada")), style("Ada", "Legato")]);
        let frame = h.view();
        apply(&h, vec![owner(KEYS, Some("Lin"))]);
        assert!(dismiss(&h, &frame).is_err());
        assert_eq!(
            h.view()
                .session
                .project
                .track(KEYS)
                .unwrap()
                .owner
                .as_deref(),
            Some("Lin")
        );
        apply(&h, vec![owner(KEYS, Some("Ada")), owner(BASS, Some("Ada"))]);
        assert!(dismiss(&h, &frame).is_err());
        apply(&h, vec![owner(BASS, None), style("Ada", "Staccato")]);
        assert!(dismiss(&h, &frame).is_err());
        assert_eq!(h.view().session.project.styles["Ada"], "Staccato");

        let frame = h.view();
        apply(&h, vec![owner(BASS, Some("Lin")), style("Lin", "Swing")]);
        assert!(dismiss(&h, &frame).is_ok());
        assert!(
            h.view()
                .session
                .project
                .track(KEYS)
                .unwrap()
                .owner
                .is_none()
        );
        assert!(!h.view().session.project.styles.contains_key("Ada"));
    }
}
