use std::collections::BTreeMap;
use std::sync::Arc;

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
    /// Each chosen track with its allocation: undo can give a replacement its id.
    tracks: BTreeMap<TrackId, Arc<()>>,
    // Only a successful hire clears the form; dismissing may happen while editing.
    pending: Option<(Receiver<Result<Done, Refusal>>, bool)>,
}

/// Whether the track at `id` is still the free one that was chosen.
fn still_free(project: &Project, id: TrackId, chosen: &Arc<()>) -> bool {
    project
        .track_by_allocation(chosen)
        .is_some_and(|t| t.id == id && t.owner.is_none())
}

/// Only the assignments and style this action can overwrite must still match
/// the frame the user acted on. The conductor checks them before the edit.
fn submit(
    handle: &Handle,
    view: &View,
    name: &str,
    needs_free: BTreeMap<TrackId, Arc<()>>,
    tx: Transaction,
) -> Receiver<Result<Done, Refusal>> {
    let before = jam::Dismissal::new(&view.session.project, name);
    handle.submit_checked(
        view.epoch(),
        tx,
        "The tracks or the player's style changed. Check the band before trying again.",
        move |p| {
            before.matches(p)
                && needs_free
                    .iter()
                    .all(|(id, chosen)| still_free(p, *id, chosen))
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
            .retain(|id, chosen| still_free(project, *id, chosen));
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
                    let mut give = self.tracks.contains_key(&track.id);
                    let label = match &track.owner {
                        Some(owner) => format!("{} · {owner}", track.name),
                        None => track.name.clone(),
                    };
                    let r = ui.add_enabled(track.owner.is_none(), Checkbox::new(&mut give, label));
                    probe::identify(&r, &format!("band.hire.track.{}", track.id.0));
                    if r.changed() {
                        if give {
                            self.tracks.insert(track.id, track.allocation.clone());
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
            let tracks: Vec<_> = self.tracks.keys().copied().collect();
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
            // The hire pressed, or none: the form may change while it is held.
            let pressed = kit::clicked_on(&go, (view.epoch(), checked.clone()));
            match checked {
                Ok(cmds) if pressed => {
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
                submit(handle, view, self.name.trim(), self.tracks.clone(), tx),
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
        let player = jam::Dismissal::new(&view.session.project, name);
        if kit::clicked_on(&r, (view.epoch(), player))
            && let Some(mut tx) = jam::release(&view.session.project, name)
        {
            tx.author = Author::User;
            tx.label = format!("Dismiss {name}");
            self.error.clear();
            self.pending = Some((submit(handle, view, name, BTreeMap::new(), tx), false));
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
        let keys = frame.session.project.track(KEYS).unwrap();
        let chosen = BTreeMap::from([(KEYS, keys.allocation.clone())]);
        submit(h, frame, "Ada", chosen, tx(cmds)).recv().unwrap()
    }
    fn dismiss(h: &Handle, frame: &View) -> Result<Done, Refusal> {
        dismiss_named(h, frame, "Ada")
    }

    fn dismiss_named(h: &Handle, frame: &View, name: &str) -> Result<Done, Refusal> {
        let mut release = jam::release(&frame.session.project, name).unwrap();
        release.author = Author::User;
        submit(h, frame, name, BTreeMap::new(), release)
            .recv()
            .unwrap()
    }

    fn imported_player() -> Session {
        let mut session = crate::command::apply_tx(
            Session::default(),
            &tx(vec![Command::AddTrack {
                name: "Keys".into(),
                role: None,
            }]),
            0,
        )
        .unwrap()
        .session;
        // A saved file can contain spaces that Hire trims from new names.
        Arc::make_mut(&mut session.project.tracks[0]).owner = Some(" Ada ".into());
        session
    }

    #[test]
    fn dismiss_checks_the_imported_name_against_the_current_owner() {
        let (h, _ports, _worker) = conductor::spawn(imported_player(), Box::new(|_| true));
        let frame = h.view();
        apply(&h, vec![owner(KEYS, Some("Lin"))]);
        let rev = h.view().session.project.rev;
        assert!(dismiss_named(&h, &frame, " Ada ").is_err());
        let view = h.view();
        assert_eq!(view.session.project.rev, rev);
        assert_eq!(
            view.session.project.track(KEYS).unwrap().owner.as_deref(),
            Some("Lin")
        );
    }

    #[test]
    fn dismiss_keeps_another_players_style_when_their_name_is_trimmed() {
        let mut session = imported_player();
        session
            .project
            .styles
            .insert("Ada".into(), "Brushes".into());
        session
            .project
            .styles
            .insert(" Ada ".into(), "Legato".into());
        let (h, _ports, _worker) = conductor::spawn(session, Box::new(|_| true));
        let frame = h.view();
        dismiss_named(&h, &frame, " Ada ").unwrap();
        let view = h.view();
        let project = &view.session.project;
        assert!(project.track(KEYS).unwrap().owner.is_none());
        assert!(!project.styles.contains_key(" Ada "));
        assert_eq!(project.styles["Ada"], "Brushes");
    }

    #[test]
    fn a_dismiss_press_or_commit_cannot_release_a_rehired_player() {
        use crate::ui::next::screen_tests::{Screen, press, release};
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        tracks(&h);
        apply(&h, vec![owner(KEYS, Some("Ada"))]);
        let frame = h.view();
        let screen = Screen::new(egui::vec2(400.0, 130.0));
        let mut hiring = Hiring::default();
        let mut draw = |events| {
            let view = h.view();
            screen.frame(events, |ui| hiring.dismiss(ui, &h, &view, "Ada", false))
        };
        let at = draw(vec![])["band.agent.Ada.dismiss"].rect.center();
        draw(press(at));
        apply(&h, vec![owner(KEYS, None), owner(KEYS, Some("Ada"))]);
        let rev = h.view().session.project.rev;
        draw(release(at));
        apply(&h, vec![]);
        assert_eq!(h.view().session.project.rev, rev);
        assert!(dismiss(&h, &frame).is_err());
        assert!(dismiss(&h, &h.view()).is_ok());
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

    /// Undo the two tracks and add Pad and Bass: Pad gets the id Keys had.
    fn replace_keys(h: &Handle) {
        h.undo().recv().unwrap().unwrap();
        apply(
            h,
            ["Pad", "Bass"]
                .map(|name| Command::AddTrack {
                    name: name.into(),
                    role: None,
                })
                .into(),
        );
        assert_eq!(h.view().session.project.track(KEYS).unwrap().name, "Pad");
    }

    #[test]
    fn a_hire_never_binds_a_track_that_replaced_the_chosen_one() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        tracks(&h);
        let frame = h.view();
        replace_keys(&h);
        assert!(hire(&h, &frame).is_err());
        assert!(
            h.view()
                .session
                .project
                .track(KEYS)
                .unwrap()
                .owner
                .is_none()
        );
    }

    #[test]
    fn a_hire_pressed_before_its_track_was_replaced_hires_nobody() {
        use crate::ui::next::screen_tests::{Screen, press, release};
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        tracks(&h);
        let screen = Screen::new(egui::vec2(400.0, 400.0));
        let draw = |hiring: &mut Hiring, events| {
            let view = h.view();
            let shown = screen.frame(events, |ui| hiring.form(ui, &h, &view));
            hiring.poll();
            shown
        };
        let choose = |hiring: &mut Hiring| {
            let view = h.view();
            let track = view.session.project.track(KEYS).unwrap();
            hiring.tracks.insert(KEYS, track.allocation.clone());
        };
        // An empty transaction lands after anything the release sent.
        let owner = || {
            apply(&h, vec![]);
            h.view().session.project.track(KEYS).unwrap().owner.clone()
        };
        let mut hiring = Hiring {
            open: true,
            name: "Ada".into(),
            ..Hiring::default()
        };
        choose(&mut hiring);
        let at = draw(&mut hiring, vec![])["band.hire.submit"].rect.center();
        draw(&mut hiring, press(at));
        replace_keys(&h);
        draw(&mut hiring, release(at));
        assert_eq!(
            owner(),
            None,
            "hired the track that replaced the chosen one"
        );

        // egui hit-tests a press against the frame before, where Hire was disabled.
        choose(&mut hiring);
        draw(&mut hiring, vec![]);
        draw(&mut hiring, press(at));
        draw(&mut hiring, release(at));
        assert_eq!(owner().as_deref(), Some("Ada"));
    }

    #[test]
    fn a_hire_never_binds_a_same_named_track_that_replaced_the_chosen_one() {
        let (h, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        tracks(&h);
        let frame = h.view();
        let chosen = frame.session.project.track(KEYS).unwrap().clone();
        h.undo().recv().unwrap().unwrap();
        tracks(&h);
        let replaced = h.view();
        let keys = replaced.session.project.track(KEYS).unwrap();
        assert_eq!(**keys, *chosen, "the same id, name and role");
        // The form drops the choice, and the conductor refuses one already sent.
        assert!(still_free(&frame.session.project, KEYS, &chosen.allocation));
        assert!(!still_free(
            &replaced.session.project,
            KEYS,
            &chosen.allocation
        ));
        assert!(hire(&h, &frame).is_err());
        let keys = h.view().session.project.track(KEYS).unwrap().clone();
        assert_eq!(keys.owner, None);
        assert!(hire(&h, &h.view()).is_ok());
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
