//! Edits preserve preorder, so moving a group moves its entire subtree.
use super::{
    Author, Performance, Project, Refusal, Track, TrackColors, TrackId, invalid, writable_track,
};
use crate::model::{TrackKind, TrackTree};
use std::collections::BTreeSet;
use std::sync::Arc;

fn movable<'a>(
    project: &'a Project,
    perf: &Performance,
    author: &Author,
    tree: &TrackTree,
    id: TrackId,
) -> Result<&'a Arc<Track>, Refusal> {
    let track = writable_track(project, author, id)?;
    if let Some(parent) = track.parent {
        writable_track(project, author, parent)?;
    }
    for t in &project.tracks[tree[&id].range.clone()] {
        if t.id != id {
            writable_track(project, author, t.id)?;
        }
        if perf.armed(t.id) {
            return invalid("disarm the track before changing its group");
        }
    }
    Ok(track)
}

pub(super) fn group(
    project: &mut Project,
    perf: &Performance,
    author: &Author,
    tracks: &[TrackId],
    name: &str,
) -> Result<TrackId, Refusal> {
    let Some(&first) = tracks.first() else {
        return invalid("select the tracks to group");
    };
    let tree = project.track_tree();
    let parent = project.track(first).ok_or(Refusal::NoTrack(first))?.parent;
    let mut selected = BTreeSet::new();
    for &track in tracks {
        if movable(project, perf, author, &tree, track)?.parent != parent {
            return invalid("select tracks in the same group");
        }
        if !selected.insert(track) {
            return invalid("each track can only appear once");
        }
    }
    let id = TrackId(project.next_id);
    project.next_id += 1;
    let group = Track {
        kind: TrackKind::Group,
        parent,
        color: TrackColors::of(&project.tracks).take(),
        ..Track::new(id, name.to_owned(), Default::default())
    };
    let mut children = vec![Arc::new(group)];
    let mut rest = Vec::with_capacity(project.tracks.len() + 1);
    let mut out = std::mem::take(&mut project.tracks).into_iter().enumerate();
    let at = selected
        .iter()
        .map(|id| tree[id].range.start)
        .min()
        .unwrap();
    while let Some((i, mut track)) = out.next() {
        if selected.contains(&track.id) {
            let followers = tree[&track.id].range.end - i - 1;
            Arc::make_mut(&mut track).parent = Some(id);
            children.push(track);
            children.extend(out.by_ref().take(followers).map(|(_, t)| t));
        } else {
            rest.push(track);
        }
    }
    rest.splice(at..at, children);
    project.tracks = rest;
    Ok(id)
}

pub(super) fn move_track(
    project: &mut Project,
    perf: &Performance,
    author: &Author,
    track: TrackId,
    group: Option<TrackId>,
) -> Result<(), Refusal> {
    let tree = project.track_tree();
    if movable(project, perf, author, &tree, track)?.parent == group {
        return Ok(());
    }
    let range = tree[&track].range.clone();
    let mut at = project.tracks.len();
    if let Some(dest) = group {
        if !writable_track(project, author, dest)?.is_group() {
            return invalid("choose a group for the track");
        }
        if range.contains(&tree[&dest].range.start) {
            return invalid("a group cannot feed itself or one of its members");
        }
        at = tree[&dest].range.end;
    }
    Arc::make_mut(&mut project.tracks[range.start]).parent = group;
    if at <= range.start {
        project.tracks[at..range.end].rotate_right(range.len());
    } else {
        project.tracks[range.start..at].rotate_left(range.len());
    }
    Ok(())
}

pub(super) fn promote(
    project: &mut Project,
    perf: &Performance,
    author: &Author,
    id: TrackId,
) -> Result<(), Refusal> {
    let tree = project.track_tree();
    let parent = movable(project, perf, author, &tree, id)?.parent;
    for track in &mut project.tracks[tree[&id].range.clone()] {
        if track.parent == Some(id) {
            Arc::make_mut(track).parent = parent;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
