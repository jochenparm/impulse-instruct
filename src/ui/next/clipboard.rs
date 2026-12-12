//! Musical clipboard for the window. The payload owns its content and has no
//! dependency on the source project's lifetime or its numeric object IDs.
use super::{
    Selection, Workspace,
    selection::{Cursor, EditSelection, Items},
};
use crate::{
    command::{At, Author, Command, NoteSpec, Transaction},
    conductor::View,
    model::{AutoPoint, Clip, ClipId, LockTarget, Note, ParamTarget, Project, Track, TrackId},
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
struct Effect {
    key: String,
    midi: bool,
}

impl From<&crate::model::Insert> for Effect {
    fn from(insert: &crate::model::Insert) -> Self {
        Self {
            key: insert.plugin.clone(),
            midi: insert.midi_effect,
        }
    }
}

#[derive(Clone)]
enum Device {
    Instrument(Option<String>),
    Insert(usize, Effect),
}

impl Device {
    fn capture(track: &Track, target: ParamTarget) -> Option<Self> {
        match target.insert {
            None => Some(Self::Instrument(
                track.instrument.as_ref().map(|i| i.plugin.clone()),
            )),
            Some(id) => track
                .inserts
                .iter()
                .enumerate()
                .find(|(_, i)| i.id == id)
                .map(|(index, i)| Self::Insert(index, i.into())),
        }
    }

    fn destination(&self, track: Option<&Track>, id: u32) -> Option<ParamTarget> {
        let insert = match self {
            Self::Instrument(expected)
                if expected.as_deref()
                    == track
                        .and_then(|t| t.instrument.as_ref())
                        .map(|i| i.plugin.as_str()) =>
            {
                None
            }
            Self::Insert(index, effect) => Some(
                track?
                    .inserts
                    .get(*index)
                    .filter(|i| i.plugin == effect.key && i.midi_effect == effect.midi)?
                    .id,
            ),
            _ => return None,
        };
        Some(ParamTarget { insert, id })
    }
}

#[derive(Clone)]
struct Material {
    track_name: String,
    role: crate::model::Role,
    instrument: Option<String>,
    inserts: Vec<Effect>,
    clip: Arc<Clip>,
    devices: Vec<Device>, // Same order as the immutable clip's automation lanes.
}

#[derive(Clone, Copy)]
enum Location {
    Unassigned,
    Scene(usize),
    Timeline { start: u32, len: u32, offset: u32 },
}

struct Entry {
    track: usize,
    content: usize,
    location: Location,
}

enum Payload {
    Clips {
        materials: Vec<Material>,
        entries: Arc<[Entry]>,
    },
    Notes(Vec<NoteSpec>),
    Points {
        device: Device,
        id: u32,
        points: Vec<AutoPoint>,
    },
}

#[derive(Clone, Copy)]
struct Edit {
    label: &'static str,
    reason_id: &'static str,
    changed: &'static str,
}

const PASTE: Edit = Edit {
    label: "Paste",
    reason_id: "edit.paste.reason",
    changed: "The paste destination changed",
};

#[derive(Default)]
pub(super) struct Clipboard {
    payload: Option<Arc<Payload>>,
    pending:
        Vec<crossbeam_channel::Receiver<Result<crate::conductor::Done, crate::command::Refusal>>>,
    duplicate: Option<duplicate::Pending>,
    notice: Option<(Edit, String)>,
    system_text: Option<String>,
    copy_pending: bool,
}

fn note_spec(n: &Note) -> NoteSpec {
    NoteSpec {
        start: n.start,
        len: n.len,
        pitch: n.pitch,
        vel: Some(n.vel),
        prob: Some(n.prob),
        ratchet: Some(n.ratchet),
        cond: Some(n.cond),
    }
}

fn track_index(p: &Project, id: TrackId) -> Option<usize> {
    p.tracks.iter().position(|t| t.id == id)
}

/// Place a second copy directly after the selected span, leaving the clipboard alone.
pub(super) fn duplicate_notes(p: &Project, selection: &EditSelection) -> Option<Vec<Command>> {
    let Items::Notes { clip, ids } = &selection.items else {
        return None;
    };
    let (_, source) = p.clip(*clip)?;
    let end = source
        .notes
        .iter()
        .filter(|n| ids.contains(&n.id))
        .try_fold(0, |end, n| Some(end.max(n.start.checked_add(n.len)?)))?;
    let Payload::Notes(copy) = Payload::copy(p, &selection.items)? else {
        return None;
    };
    paste::insert_notes(source, copy, end)
}

/// A context menu can retain the copied material's destination requirements
/// without copying the notes or automation points when it opens.
#[derive(Clone)]
pub(super) struct Kind(Option<Arc<Payload>>);

impl Kind {
    pub fn can_paste(&self, p: &Project, selection: &EditSelection) -> bool {
        self.0
            .as_deref()
            .is_some_and(|payload| payload.can_paste(p, selection))
    }
}

impl Clipboard {
    pub(super) fn copy_at(&mut self, project: &Project, selection: &EditSelection) -> bool {
        // A pending edit may still own missing items. Copy only what was visible
        // in the shortcut frame or the context menu's captured project.
        let mut visible = selection.clone();
        visible.retain_live_items(project, true);
        if let Some(payload) = Payload::copy(project, &visible.items) {
            self.payload = Some(Arc::new(payload));
            self.system_text = Some(format!(
                "Kapellmeister selection in window {}",
                std::process::id()
            ));
            self.copy_pending = true;
            self.notice = None;
            true
        } else {
            false
        }
    }
    pub(super) fn paste_at(
        &mut self,
        handle: &crate::conductor::Handle,
        epoch: u64,
        p: &Project,
        selection: &EditSelection,
        menu_project: Option<&Project>,
    ) -> bool {
        let Some(payload) = &self.payload else {
            return false;
        };
        if menu_project.is_some_and(|pressed| !payload.same_destinations(pressed, p, selection)) {
            self.notice = Some((PASTE, PASTE.changed.into()));
            return false;
        }
        let Some(cmds) = self
            .kind()
            .can_paste(p, selection)
            .then(|| payload.plan(p, selection))
            .flatten()
        else {
            self.notice = Some((
                PASTE,
                "Choose an unlocked destination compatible with the copied selection.".into(),
            ));
            return false;
        };
        self.notice = None;
        let reply = submit_edit(handle, epoch, p, cmds, PASTE);
        self.pending.push(reply);
        true
    }

    pub fn kind(&self) -> Kind {
        Kind(self.payload.clone())
    }

    pub fn reset_feedback(&mut self) {
        self.pending.clear();
        self.duplicate = None;
        self.notice = None;
    }
    pub fn owns_text(&self, text: &str) -> bool {
        self.system_text.as_deref() == Some(text)
    }
    pub fn finish(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.copy_pending)
            && let Some(s) = &self.system_text
        {
            ctx.copy_text(s.clone());
        }
        self.pending.retain(|reply| match reply.try_recv() {
            Ok(Err(why)) => {
                self.notice = Some((PASTE, why.to_string()));
                false
            }
            Err(crossbeam_channel::TryRecvError::Empty) => true,
            _ => false,
        });
        if let Some((edit, why)) = &self.notice {
            let mut open = true;
            egui::Window::new(edit.label)
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    crate::ui::probe::identify(&ui.label(why), edit.reason_id);
                });
            if !open {
                self.notice = None;
            }
        }
    }
}

pub(super) fn can_copy(p: &Project, selection: &EditSelection) -> bool {
    match &selection.items {
        Items::None => false,
        Items::Clips(cells) => !cells.is_empty() && cells.iter().all(|c| c.is_live(p)),
        Items::Placements(ps) => ps
            .iter()
            .any(|(t, x)| p.track(*t).is_some_and(|t| t.timeline.contains(x))),
        Items::Time { tracks, start, end } => {
            capture::visit_range(p, tracks, *start, *end, |_, _, _| Some(())).is_some()
        }
        Items::Notes { clip, ids } => p
            .clip(*clip)
            .is_some_and(|(_, c)| c.notes.iter().any(|n| ids.contains(&n.id))),
        Items::Points {
            clip,
            target,
            ticks,
        } => p.clip(*clip).is_some_and(|(_, c)| {
            c.automation
                .iter()
                .find(|a| a.target == *target)
                .is_some_and(|a| a.points.iter().any(|pt| ticks.contains(&pt.tick)))
        }),
    }
}

impl Workspace {
    pub fn can_copy_selection(&self, view: &View) -> bool {
        can_copy(view.project_at(self.handle.clock().1), &self.selection)
    }
    pub fn copy_selection(&mut self, view: &View) -> bool {
        let project = view.project_at(self.handle.clock().1);
        self.clipboard.copy_at(project, &self.selection)
    }
    pub fn can_paste_selection(&self, view: &View) -> bool {
        let p = view.project_at(self.handle.clock().1);
        self.clipboard.kind().can_paste(p, &self.selection)
    }
    pub fn paste_selection(&mut self, view: &View) -> bool {
        self.clipboard.paste_at(
            &self.handle,
            view.epoch(),
            view.project_at(self.handle.clock().1),
            &self.selection,
            None,
        )
    }
}

/// The snapshot may have been replaced between painting a destination and applying
/// the keystroke. Restored object numbers alone cannot identify its allocations.
fn submit_edit(
    handle: &crate::conductor::Handle,
    epoch: u64,
    p: &Project,
    cmds: Vec<Command>,
    edit: Edit,
) -> crossbeam_channel::Receiver<Result<crate::conductor::Done, crate::command::Refusal>> {
    let revision = p.rev;
    let next_id = p.next_id;
    let owners = p.tracks.clone();
    let scenes = p.scenes.clone();
    handle.submit_checked(
        epoch,
        Transaction {
            at: At::Now,
            author: Author::User,
            label: edit.label.into(),
            cmds,
        },
        edit.changed,
        move |now| {
            now.rev == revision
                && now.next_id == next_id
                && owners.len() == now.tracks.len()
                && scenes.len() == now.scenes.len()
                && owners
                    .iter()
                    .zip(&now.tracks)
                    .all(|(a, b)| Arc::ptr_eq(a, b))
                && scenes
                    .iter()
                    .zip(&now.scenes)
                    .all(|(a, b)| Arc::ptr_eq(a, b))
        },
    )
}

mod capture;
mod duplicate;
mod paste;
#[cfg(test)]
mod tests;
