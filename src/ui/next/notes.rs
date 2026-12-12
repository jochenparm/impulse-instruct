//! Selection edits keep the clip and note set shown when the action began.
use super::{
    Selection, Workspace, clipboard,
    kit::{
        self,
        shortcuts::{Action, NoteAction, Nudge},
    },
    selection::{EditSelection, Items},
    style, tokens,
};
use crate::{
    command::{At, Author, Command, Refusal, Transaction},
    conductor::{Done, Handle, View},
    model::{Clip, Project, SIXTEENTH, TrackId},
    ui::{piano_roll::GRIDS, probe},
};
use crossbeam_channel::{Receiver, TryRecvError};
use egui::{Context, Key};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

#[derive(Default)]
pub(super) struct Actions {
    draft: Option<Quantize>,
    pending: Option<Pending>,
    keys: VecDeque<(Target, Adjustment)>,
    copied: Option<(u64, EditSelection, Arc<Clip>)>,
    error: Option<String>,
}

struct Target {
    epoch: u64,
    track: TrackId,
    clip: Arc<Clip>,
    ids: Vec<u32>,
}

impl Target {
    /// Like a pointer drag, move the selection by a common delta. Length edits
    /// apply to each note's own end, including when lengths differ.
    fn nudge(&self, nudge: Nudge, step: u32) -> Vec<Command> {
        let clip = self.clip.id;
        let mut selected = self
            .clip
            .notes
            .iter()
            .filter(|n| self.ids.binary_search(&n.id).is_ok());
        match nudge {
            Nudge::Earlier | Nudge::Later => {
                let Some(first) = selected.next() else {
                    return Vec::new();
                };
                let last = selected.next_back().unwrap_or(first);
                let ticks = if nudge == Nudge::Earlier {
                    -i64::from(step.min(first.start))
                } else {
                    i64::from(step.min(self.clip.len - 1 - last.start))
                };
                if ticks == 0 {
                    return Vec::new();
                }
                vec![Command::MoveNotes {
                    clip,
                    ids: self.ids.clone(),
                    ticks,
                    semitones: 0,
                }]
            }
            Nudge::Shorten | Nudge::Lengthen => {
                let mut groups = BTreeMap::<u32, Vec<u32>>::new();
                for n in selected {
                    let len = if nudge == Nudge::Shorten {
                        n.len.saturating_sub(step).max(1)
                    } else {
                        // An existing tail can extend past a shortened loop.
                        n.len
                            .saturating_add(step)
                            .min(self.clip.len - n.start)
                            .max(n.len)
                    };
                    if len != n.len {
                        groups.entry(len).or_default().push(n.id);
                    }
                }
                groups
                    .into_iter()
                    .map(|(len, ids)| Command::EditNotes {
                        clip,
                        ids,
                        len: Some(len),
                        vel: None,
                        prob: None,
                        ratchet: None,
                        cond: None,
                    })
                    .collect()
            }
        }
    }

    fn same_notes(&self, clip: &Clip) -> bool {
        clip.same_instance(&self.clip)
            && clip.len == self.clip.len
            && clip.next_note == self.clip.next_note
            && Arc::ptr_eq(&clip.notes, &self.clip.notes)
    }

    fn matches(&self, project: &Project) -> bool {
        project
            .clip(self.clip.id)
            .is_some_and(|(t, c)| t.id == self.track && self.same_notes(c))
    }
}

struct Pending {
    reply: Receiver<Result<Done, Refusal>>,
    original: Arc<Clip>,
    duplicate: Option<EditSelection>,
}

enum Adjustment {
    Nudge(Nudge, u32),
    Transpose(i32),
    Remove,
}

struct Quantize {
    target: Target,
    grid: u32,
    strength: u8,
    ends: bool,
}

impl Actions {
    pub fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub fn run(
        &mut self,
        action: Action,
        handle: &Handle,
        epoch: u64,
        project: &Project,
        selection: &EditSelection,
        step: u32,
    ) {
        let Items::Notes { clip, ids } = &selection.items else {
            return;
        };
        let Some((track, original)) = project.clip(*clip) else {
            return;
        };
        if selection.focus != Selection::Clip(track.id, *clip) || ids.is_empty() {
            return;
        }
        let target = Target {
            epoch,
            track: track.id,
            clip: original.clone(),
            ids: ids.iter().copied().collect(),
        };
        let key = match action {
            Action::Notes(NoteAction::Nudge(nudge)) => Adjustment::Nudge(nudge, step),
            Action::Notes(NoteAction::Transpose(interval)) => {
                Adjustment::Transpose(interval as i32)
            }
            Action::Notes(NoteAction::Delete) => Adjustment::Remove,
            Action::Notes(NoteAction::Quantize) => {
                self.draft = Some(Quantize {
                    target,
                    grid: SIXTEENTH,
                    strength: 75,
                    ends: true,
                });
                return;
            }
            Action::Duplicate => {
                let Some(cmds) = clipboard::duplicate_notes(project, selection) else {
                    self.error = Some("The selected notes cannot be duplicated here.".into());
                    return;
                };
                self.submit(
                    handle,
                    target,
                    "Duplicate notes",
                    cmds,
                    Some(selection.clone()),
                );
                return;
            }
            _ => return,
        };
        self.keys.push_back((target, key));
        self.advance(handle);
    }

    /// Build each command from the preceding edit's result. Recompute bounds
    /// and individual lengths even when several keys arrived in one frame.
    fn advance(&mut self, handle: &Handle) {
        while self.pending.is_none()
            && let Some((target, key)) = self.keys.pop_front()
        {
            let clip = target.clip.id;
            let (label, cmds) = match key {
                Adjustment::Nudge(nudge, step) => {
                    let label = match nudge {
                        Nudge::Earlier | Nudge::Later => "Move notes",
                        Nudge::Shorten | Nudge::Lengthen => "Resize notes",
                    };
                    (label, target.nudge(nudge, step))
                }
                Adjustment::Transpose(semitones) => (
                    "Transpose notes",
                    vec![Command::Transpose {
                        clip,
                        ids: Some(target.ids.clone()),
                        semitones,
                    }],
                ),
                Adjustment::Remove => (
                    "Remove selected notes",
                    vec![Command::RemoveNotes {
                        clip,
                        ids: target.ids.clone(),
                    }],
                ),
            };
            if !cmds.is_empty() {
                self.submit(handle, target, label, cmds, None);
            }
        }
    }

    fn submit(
        &mut self,
        handle: &Handle,
        target: Target,
        label: &str,
        cmds: Vec<Command>,
        duplicate: Option<EditSelection>,
    ) {
        self.copied = None;
        self.error = None;
        let tx = Transaction {
            at: At::Now,
            author: Author::User,
            label: label.into(),
            cmds,
        };
        let original = target.clip.clone();
        let reply =
            handle.submit_checked(target.epoch, tx, "The selected notes changed", move |p| {
                target.matches(p)
            });
        self.pending = Some(Pending {
            reply,
            original,
            duplicate,
        });
    }

    fn settle(&mut self, project: &Project, selection: &mut EditSelection) {
        if let Some(pending) = self.pending.take() {
            match pending.reply.try_recv() {
                Ok(Ok(done)) => {
                    // Only advance keys aimed at these exact notes. The next
                    // submit still checks this version in the conductor, so a
                    // concurrent writer cannot lend us its replacement notes.
                    if let Some(clip) = done.adjusted_clip {
                        for (target, _) in &mut self.keys {
                            if target.same_notes(&pending.original) {
                                target.clip = clip.clone();
                            }
                        }
                    }
                    self.copied = pending.duplicate.map(|s| (done.rev, s, pending.original));
                }
                Ok(Err(reason)) => self.error = Some(reason.to_string()),
                Err(TryRecvError::Disconnected) => self.error = Some("The editor stopped.".into()),
                Err(TryRecvError::Empty) => self.pending = Some(pending),
            }
        }
        // A receipt can precede its frame. Don't let it overwrite a newer selection.
        if let Some((rev, selected, original)) = self.copied.take()
            && *selection == selected
        {
            if project.rev < rev {
                self.copied = Some((rev, selected, original));
            } else if project.rev == rev
                && let Some((track, clip)) = project.clip(original.id)
                && clip.same_instance(&original)
                && let Some(first) = clip.notes.iter().find(|n| n.id >= original.next_note)
            {
                let ids = (original.next_note..clip.next_note).collect();
                selection.reconcile(|s| s.notes(track.id, clip.id, first.start, ids));
            }
        }
    }

    pub fn show(&mut self, ctx: &Context, workspace: &mut Workspace, view: &View) {
        let project = view.project_at(workspace.handle.clock().1);
        self.settle(project, &mut workspace.selection);
        self.advance(&workspace.handle);
        if !self.keys.is_empty() {
            ctx.request_repaint();
        }
        if let Some(reason) = &self.error {
            let mut open = true;
            egui::Window::new("Edit notes")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    probe::identify(&ui.label(reason), "edit.notes.error");
                });
            if !open {
                self.error = None;
            }
        }
        let Some(mut draft) = self.draft.take() else {
            return;
        };
        if draft.target.epoch != view.epoch() || !draft.target.matches(project) {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("edit.quantize"))
            .backdrop_color(tokens::SHORTCUT_SCRIM)
            .frame(style::panel().inner_margin(tokens::SPACE_LG as i8))
            .show(ctx, |ui| draft.controls(ui));
        if modal.inner {
            let cmd = Command::Quantize {
                clip: draft.target.clip.id,
                ids: Some(draft.target.ids.clone()),
                grid: draft.grid,
                strength: f32::from(draft.strength) / 100.0,
                ends: draft.ends,
            };
            self.submit(
                &workspace.handle,
                draft.target,
                "Quantize notes",
                vec![cmd],
                None,
            );
        } else if !modal.should_close() {
            self.draft = Some(draft);
        }
    }
}

impl Quantize {
    fn controls(&mut self, ui: &mut egui::Ui) -> bool {
        let n = self.target.ids.len();
        ui.horizontal(|ui| {
            ui.heading(format!(
                "Quantize {n} note{}",
                if n == 1 { "" } else { "s" }
            ));
            kit::keycap(ui, "Enter");
        });
        let name = GRIDS
            .into_iter()
            .find(|(_, ticks)| *ticks == self.grid)
            .unwrap()
            .0;
        ui.horizontal(|ui| {
            ui.label("Grid");
            let combo = egui::ComboBox::from_id_salt("quantize.grid")
                .selected_text(name)
                .show_ui(ui, |ui| {
                    for (name, ticks) in GRIDS.into_iter().filter(|(_, ticks)| *ticks > 1) {
                        let row = ui.selectable_value(&mut self.grid, ticks, name);
                        probe::identify(&row, &format!("quantize.grid.{ticks}"));
                    }
                });
            probe::identify(&combo.response, "quantize.grid");
        });
        ui.horizontal(|ui| {
            ui.label("Strength");
            let strength = kit::slider(
                ui,
                egui::Slider::new(&mut self.strength, 0..=100).suffix(" %"),
                tokens::HEAT,
            );
            probe::identify(&strength, "quantize.strength");
        });
        ui.horizontal(|ui| {
            if kit::pill(ui, "quantize.starts", "Starts", !self.ends).clicked() {
                self.ends = false;
            }
            if kit::pill(ui, "quantize.ends", "Starts and ends", self.ends).clicked() {
                self.ends = true;
            }
        });
        ui.horizontal(|ui| {
            if kit::button(ui, "quantize.cancel", "Cancel").clicked() {
                ui.close();
            }
            kit::button(ui, "quantize.apply", "Apply").clicked()
                || (!ui.ctx().text_edit_focused()
                    && !egui::Popup::is_any_open(ui.ctx())
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)))
        })
        .inner
    }
}

#[cfg(test)]
mod keys;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{Session, apply_tx},
        model::ClipId,
    };
    use serde_json::json;

    #[test]
    fn nudging_respects_the_outermost_start_and_keeps_long_tails() {
        let session = apply_tx(
            Session::default(),
            &Transaction {
                at: At::Now,
                author: Author::User,
                label: "Phrase".into(),
                cmds: serde_json::from_value(json!([
                    {"cmd":"add_track","name":"Keys"},
                    {"cmd":"add_clip","track":0,"bars":1,"notes":[
                        {"start":10,"len":1,"pitch":60},
                        {"start":3600,"len":480,"pitch":62}
                    ]}
                ]))
                .unwrap(),
            },
            0,
        )
        .unwrap()
        .session;
        let mut target = Target {
            epoch: 0,
            track: TrackId(0),
            clip: session.project.tracks[0].clips[0].clone(),
            ids: vec![1, 2],
        };
        assert!(matches!(target.nudge(Nudge::Earlier, 240).as_slice(),
            [Command::MoveNotes { ticks: -10, ids, .. }] if ids == &[1, 2]));
        assert!(matches!(target.nudge(Nudge::Later, 240).as_slice(),
            [Command::MoveNotes { ticks: 239, ids, .. }] if ids == &[1, 2]));
        target.ids = vec![2];
        assert!(target.nudge(Nudge::Lengthen, 240).is_empty());
        target.ids = vec![1];
        assert!(target.nudge(Nudge::Shorten, 240).is_empty());
    }

    #[test]
    fn copied_notes_follow_the_receipt_only_in_the_original_clip_and_selection() {
        let tx = |cmds| Transaction {
            at: At::Now,
            author: Author::User,
            label: "Edit".into(),
            cmds,
        };
        let seeded = apply_tx(
            Session::default(),
            &tx(serde_json::from_value(json!([
                {"cmd":"add_track","name":"Keys"},
                {"cmd":"add_clip","track":0,"bars":1,"notes":[{"start":3600,"len":240,"pitch":62}]}
            ]))
            .unwrap()),
            0,
        )
        .unwrap()
        .session;
        let mut selection = EditSelection::default();
        selection.notes(TrackId(0), ClipId(1), 3600, [1].into());
        let target = Target {
            epoch: 0,
            track: TrackId(0),
            clip: seeded.project.tracks[0].clips[0].clone(),
            ids: vec![1],
        };
        let cmds = clipboard::duplicate_notes(&seeded.project, &selection).unwrap();
        let after = apply_tx(seeded.clone(), &tx(cmds), 0)
            .unwrap()
            .session
            .project;
        assert_eq!(after.tracks[0].clips[0].len, 4080);
        let mut reused = after.clone();
        Arc::make_mut(&mut Arc::make_mut(&mut reused.tracks[0]).clips[0]).allocation =
            Arc::default();
        let mut old_id = seeded.project.clone();
        Arc::make_mut(&mut Arc::make_mut(&mut old_id.tracks[0]).clips[0]).allocation =
            Arc::default();
        assert!(target.matches(&seeded.project));
        assert!(!target.matches(&old_id));
        assert!(!target.matches(&after));

        let ready = || Actions {
            copied: Some((after.rev, selection.clone(), target.clip.clone())),
            ..Default::default()
        };
        let mut actions = ready();
        let mut visible = selection.clone();
        actions.settle(&seeded.project, &mut visible);
        assert_eq!(visible, selection);
        actions.settle(&after, &mut visible);
        assert_eq!(visible.note_ids(ClipId(1)), [2].into());
        let mut later = selection.clone();
        later.track(TrackId(0));
        let unchanged = later.clone();
        ready().settle(&after, &mut later);
        assert_eq!(later, unchanged);
        let mut old = selection.clone();
        ready().settle(&reused, &mut old);
        assert_eq!(old, selection);
    }
}
