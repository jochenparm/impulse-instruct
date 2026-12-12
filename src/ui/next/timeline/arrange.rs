//! Splitting and joining use the selection shown in the arrangement.
use super::*;
use kit::shortcuts::Action;
use std::collections::BTreeMap;

#[derive(Default)]
pub(in crate::ui::next) struct Plan {
    cmds: Vec<Command>,
    owners: Vec<Arc<Track>>,
    starts: Vec<(TrackId, u32)>,
}

pub(super) struct Pending {
    selection: EditSelection,
    starts: Vec<(TrackId, u32)>,
    reply: crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>>,
    done: Option<Done>,
}

fn at(track: &Track, start: u32) -> Option<Placement> {
    let i = track
        .timeline
        .binary_search_by_key(&start, |p| p.start)
        .ok()?;
    Some(track.timeline[i])
}

// A later edit can leave the result intact, or reuse its coordinates and clip ID.
fn surviving_placement(
    done: &Done,
    project: &Project,
    id: TrackId,
    start: u32,
) -> Option<(TrackId, Placement)> {
    let original = done.committed_tracks.iter().find(|t| t.id == id)?;
    let track = project.track(id)?;
    let p = at(original, start)?;
    if !Arc::ptr_eq(original, track) {
        let clip = original.clips.iter().find(|c| c.id == p.clip)?;
        if !Arc::ptr_eq(&original.allocation, &track.allocation)
            || at(track, start)? != p
            || !track
                .clips
                .iter()
                .any(|c| c.id == p.clip && c.same_instance(clip))
        {
            return None;
        }
    }
    Some((id, p))
}

impl Workspace {
    pub(in crate::ui::next) fn placement_plan(&self, view: &View, action: Action) -> Option<Plan> {
        let tick = self.handle.clock().1;
        self.timeline
            .plan(action, view.project_at(tick), &self.selection, tick as u32)
    }
}

impl Timeline {
    pub(in crate::ui::next) fn plan(
        &self,
        action: Action,
        project: &Project,
        selection: &EditSelection,
        playhead: u32,
    ) -> Option<Plan> {
        if self.arrangement.is_some() {
            return None;
        }
        let mut rows = BTreeMap::<TrackId, Vec<Placement>>::new();
        let cut = match selection.cursor {
            Some(Cursor::TimelineInsert(_, at)) => at,
            Some(Cursor::Timeline(_, tick)) if selection.items == Items::None => {
                u32::try_from(tick).ok()?
            }
            _ => playhead,
        };
        let mut cuts = vec![cut];
        match &selection.items {
            Items::Placements(ps) => {
                for &(id, p) in ps {
                    rows.entry(id).or_default().push(p);
                }
            }
            Items::Time { tracks, start, end } => {
                // Both cuts can be in one placement. Split the right edge first
                // so the left edge still refers to the original start.
                cuts = vec![u32::try_from(*end).ok()?, u32::try_from(*start).ok()?];
                for &id in tracks {
                    for &p in &project.track(id)?.timeline {
                        if p.start < cuts[0] && p.end() > cuts[1] {
                            if action == Action::Join && (p.start < cuts[1] || p.end() > cuts[0]) {
                                return None;
                            }
                            rows.entry(id).or_default().push(p);
                        }
                    }
                }
            }
            Items::None if action == Action::Split => {
                let id = match selection.cursor {
                    Some(Cursor::TimelineInsert(Some(id), _)) => id,
                    _ => match selection.focus {
                        Selection::Track(id) => id,
                        _ => return None,
                    },
                };
                let p = project
                    .track(id)?
                    .timeline
                    .iter()
                    .find(|p| p.start < cut && cut < p.end())?;
                rows.insert(id, vec![*p]);
            }
            _ => return None,
        }
        let mut plan = Plan::default();
        for (track, mut ps) in rows {
            let owner = project.track(track)?;
            ps.sort_unstable_by_key(|p| p.start);
            let first = ps.first()?.start;
            if action == Action::Join {
                // JoinPlacements includes everything between its two endpoints.
                // Never pull an unselected placement into the new clip.
                let i = owner.timeline.partition_point(|p| p.start < first);
                if ps.len() < 2 || owner.timeline.get(i..i + ps.len())? != ps {
                    return None;
                }
                plan.cmds.push(Command::JoinPlacements {
                    track,
                    from: first,
                    to: ps.last()?.start,
                });
                plan.starts.push((track, first));
            } else {
                for p in ps {
                    if at(owner, p.start) != Some(p) {
                        return None;
                    }
                    plan.starts.push((track, p.start));
                    for &at in &cuts {
                        if p.start < at && at < p.end() {
                            plan.cmds.push(Command::SplitPlacement {
                                track,
                                start: p.start,
                                at,
                            });
                            plan.starts.push((track, at));
                        }
                    }
                }
            }
            plan.owners.push(Arc::clone(owner));
        }
        (!plan.cmds.is_empty()).then_some(plan)
    }

    pub(in crate::ui::next) fn arrange(
        &mut self,
        handle: &Handle,
        epoch: u64,
        selection: &EditSelection,
        plan: Plan,
    ) {
        let label = match plan.cmds[0] {
            Command::JoinPlacements { .. } => "Join placements",
            _ => "Split placements",
        };
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: label.into(),
            cmds: plan.cmds,
        };
        let reply = handle.submit_checked(
            epoch,
            tx,
            "The selected placements changed",
            move |project| {
                plan.owners
                    .iter()
                    .all(|t| project.track(t.id).is_some_and(|live| Arc::ptr_eq(t, live)))
            },
        );
        self.message.clear();
        self.arrangement = Some(Pending {
            selection: selection.clone(),
            starts: plan.starts,
            reply,
            done: None,
        });
    }

    pub(super) fn create_clip(
        &mut self,
        frame: &LaneFrame<'_>,
        selection: &EditSelection,
        track: TrackId,
        start: u32,
    ) {
        use super::super::selection::create;
        self.message.clear();
        self.arrangement = Some(Pending {
            selection: selection.clone(),
            starts: vec![(track, start)],
            reply: create::submit(
                frame.handle,
                frame.view.epoch(),
                frame.project,
                track,
                create::Destination::Bar(start),
            ),
            done: None,
        });
    }

    pub(super) fn finish_arrangement(&mut self, project: &Project, selection: &mut EditSelection) {
        use crossbeam_channel::TryRecvError;
        let Some(mut pending) = self.arrangement.take() else {
            return;
        };
        let done = if let Some(done) = pending.done.take() {
            done
        } else {
            match pending.reply.try_recv() {
                Ok(Ok(done)) => done,
                Ok(Err(err)) => {
                    self.message = err.to_string();
                    return;
                }
                Err(TryRecvError::Empty) => {
                    self.arrangement = Some(pending);
                    return;
                }
                Err(TryRecvError::Disconnected) => return,
            }
        };
        // Choosing a new paste position doesn't give up a selection.
        if pending.selection.focus != selection.focus
            || pending.selection.items != selection.items
            || matches!(selection.items, Items::Time { .. })
            || (matches!(selection.items, Items::None)
                && pending.selection.cursor != selection.cursor)
        {
            return;
        }
        if project.rev < done.rev {
            pending.done = Some(done);
            self.arrangement = Some(pending);
        } else {
            let result: Option<Vec<_>> = pending
                .starts
                .iter()
                .map(|&(id, start)| surviving_placement(&done, project, id, start))
                .collect();
            if let Some(ps) = result {
                selection.reconcile(|s| s.placements(ps, false));
                self.follow_placement(selection);
            }
        }
    }
}
