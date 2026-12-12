//! Duplicate uses the original material, without replacing the clipboard.
use super::*;
use crate::{
    command::Created,
    conductor::{Done, Handle},
    model::{Placement, SceneId},
    ui::next::selection::Cell,
};

const DUPLICATE: Edit = Edit {
    label: "Duplicate clips",
    reason_id: "edit.duplicate.reason",
    changed: "The duplicate destination changed",
};

pub(super) struct Pending {
    before: EditSelection,
    after: EditSelection,
    reply: crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>,
    done: Option<Done>,
}

// A time selection owns its rests as well as its notes. The Timeline is sorted
// and placements never overlap, so both edges can be found without a full scan.
fn placements_in(lane: &[Placement], start: u64, end: u64) -> &[Placement] {
    let tail = &lane[lane.partition_point(|x| u64::from(x.end()) <= start)..];
    &tail[..tail.partition_point(|x| u64::from(x.start) < end)]
}

fn copies_survive(p: &Project, done: &Done, after: &EditSelection) -> bool {
    if p.rev == done.rev {
        return true;
    }
    if let Items::Clips(cells) = &after.items
        && !cells.iter().all(|c| c.is_live(p))
    {
        return false;
    }
    if let Items::Time { tracks, start, end } = &after.items {
        for &id in tracks {
            let (Some(was), Some(now)) = (
                done.committed_tracks.iter().find(|t| t.id == id),
                p.track(id),
            ) else {
                return false;
            };
            if !Arc::ptr_eq(&was.allocation, &now.allocation)
                || placements_in(&was.timeline, *start, *end)
                    != placements_in(&now.timeline, *start, *end)
            {
                return false;
            }
        }
    }
    done.created.iter().all(|created| {
        let Created::Clip(id) = created else {
            return true;
        };
        let Some((track, clip)) = p.clip(*id) else {
            return false;
        };
        let Some(original) = done.committed_tracks.iter().find(|t| t.id == track.id) else {
            return false;
        };
        // A time range can contain several placements of the same new clip.
        Arc::ptr_eq(original, track)
            || (original
                .clips
                .iter()
                .any(|c| c.id == *id && c.same_instance(clip))
                && original
                    .timeline
                    .iter()
                    .filter(|x| x.clip == *id)
                    .eq(track.timeline.iter().filter(|x| x.clip == *id)))
    })
}

struct Plan {
    cmds: Vec<Command>,
    copies: BTreeMap<ClipId, ClipId>,
    next: u32,
}

impl Plan {
    fn allocate(&mut self, command: Command) -> Option<u32> {
        let id = self.next;
        self.next = id.checked_add(1)?;
        self.cmds.push(command);
        Some(id)
    }

    fn copy(&mut self, project: &Project, track: TrackId, clip: ClipId) -> Option<ClipId> {
        if let Some(&id) = self.copies.get(&clip) {
            return Some(id);
        }
        let (owner, source) = project.clip(clip)?;
        if owner.id != track {
            return None;
        }
        paste::writable(project, track, None)?;
        for lane in &source.automation {
            paste::writable_param(project, track, lane.target)?;
        }
        let id = ClipId(self.allocate(Command::DuplicateClip { clip })?);
        self.copies.insert(clip, id);
        Some(id)
    }

    fn cells(&mut self, p: &Project, cells: &[Cell]) -> Option<Vec<Cell>> {
        let mut rows: Vec<SceneId> = p.scenes.iter().map(|s| s.id).collect();
        let mut positioned = Vec::new();
        for &cell in cells {
            if !cell.is_live(p) {
                return None;
            }
            let row = cell.scene.and_then(|id| rows.iter().position(|&s| s == id));
            positioned.push((cell, row));
        }
        let first = positioned
            .iter()
            .filter_map(|(_, row)| *row)
            .min()
            .unwrap_or(0);
        let last = positioned
            .iter()
            .filter_map(|(_, row)| *row)
            .max()
            .unwrap_or(0);
        // Keep the relative shape and skip occupied slots, including on other selected tracks.
        let shift = (last + 1 - first..=rows.len() + 1).find(|delta| {
            positioned.iter().all(|(c, row)| {
                row.and_then(|i| p.scenes.get(i + delta))
                    .is_none_or(|s| !s.clips.contains_key(&c.track))
            })
        })?;
        let mut copies = Vec::new();
        for (c, row) in positioned {
            let clip = self.copy(p, c.track, c.clip)?;
            let scene = if let Some(i) = row {
                let dest = i + shift;
                while dest >= rows.len() {
                    let name = format!("Scene {}", rows.len() + 1);
                    rows.push(SceneId(self.allocate(Command::AddScene { name })?));
                }
                let scene = rows[dest];
                self.cmds.push(Command::SetSceneClip {
                    scene,
                    track: c.track,
                    clip: Some(clip),
                });
                Some(scene)
            } else {
                None
            };
            copies.push(Cell {
                track: c.track,
                scene,
                clip,
            });
        }
        Some(copies)
    }

    fn place(&mut self, p: &Project, track: TrackId, mut part: Placement) -> Option<Placement> {
        let end = part.start.checked_add(part.len)?;
        let lane = &p.track(track)?.timeline;
        if !placements_in(lane, part.start.into(), end.into()).is_empty() {
            return None;
        }
        part.clip = self.copy(p, track, part.clip)?;
        self.cmds.push(Command::PlaceClip {
            clip: part.clip,
            start: part.start,
            len: part.len,
            offset: Some(part.offset),
        });
        Some(part)
    }
}

fn plan(p: &Project, selection: &EditSelection) -> Option<(Vec<Command>, EditSelection)> {
    let mut plan = Plan {
        cmds: Vec::new(),
        copies: BTreeMap::new(),
        next: p.next_id,
    };
    let mut after = EditSelection::default();
    match &selection.items {
        Items::Clips(cells) => after.cells(plan.cells(p, cells)?, false),
        Items::Placements(parts) => {
            let first = parts.iter().map(|(_, x)| x.start).min()?;
            let end = parts.iter().map(|(_, x)| x.end()).max()?;
            let mut placed = Vec::new();
            for &(track, x) in parts {
                if !p.track(track)?.timeline.contains(&x) {
                    return None;
                }
                let start = x.start.checked_add(end - first)?;
                placed.push((track, plan.place(p, track, Placement { start, ..x })?));
            }
            after.placements(placed, false);
        }
        Items::Time { tracks, start, end } => {
            let right = end.checked_add(end.checked_sub(*start)?)?;
            u32::try_from(right).ok()?;
            let origin = u32::try_from(*end).ok()?;
            for &id in tracks {
                if !placements_in(&p.track(id)?.timeline, *end, right).is_empty() {
                    return None;
                }
            }
            capture::visit_range(p, tracks, *start, *end, |track, clip, location| {
                let Location::Timeline { start, len, offset } = location else {
                    return None;
                };
                let start = origin.checked_add(start)?;
                plan.place(
                    p,
                    track,
                    Placement {
                        clip,
                        start,
                        len,
                        offset,
                    },
                )?;
                Some(())
            })?;
            after.time(tracks.clone(), *end, right);
        }
        _ => return None,
    }
    (!plan.cmds.is_empty()).then_some((plan.cmds, after))
}

impl Clipboard {
    pub fn can_duplicate(p: &Project, selection: &EditSelection) -> bool {
        plan(p, selection).is_some()
    }

    pub fn duplicate_at(
        &mut self,
        handle: &Handle,
        epoch: u64,
        p: &Project,
        selection: &EditSelection,
    ) {
        if self.duplicate.is_some() {
            return;
        }
        let Some((cmds, after)) = plan(p, selection) else {
            return;
        };
        self.notice = None;
        let reply = submit_edit(handle, epoch, p, cmds, DUPLICATE);
        self.duplicate = Some(Pending {
            before: selection.clone(),
            after,
            reply,
            done: None,
        });
    }

    pub fn finish_duplicate(&mut self, p: &Project, selection: &mut EditSelection) -> bool {
        let Some(pending) = &mut self.duplicate else {
            return false;
        };
        if pending.done.is_none() {
            match pending.reply.try_recv() {
                Ok(Ok(done)) => pending.done = Some(done),
                Ok(Err(err)) => {
                    self.notice = Some((DUPLICATE, err.to_string()));
                    self.duplicate = None;
                    return false;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return false,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.duplicate = None;
                    return false;
                }
            }
        }
        let done = pending.done.as_ref().unwrap();
        if done.rev > p.rev {
            return false;
        }
        let follow = selection.items == pending.before.items
            && selection.focus == pending.before.focus
            && copies_survive(p, done, &pending.after);
        let pending = self.duplicate.take().unwrap();
        if !follow {
            return false;
        }
        selection.reconcile(|s| *s = pending.after);
        true
    }
}
