use super::{Author, Refusal, arrangeable, invalid, writable};
use crate::model::{Performance, Placement, Project, SceneId, SongTransport};
use std::sync::Arc;

pub(super) fn use_if_arranged(project: &Project, perf: &mut Performance) {
    if perf.song.is_none() && (project.loop_region.is_some() || project.timeline_end() > 0) {
        perf.song = Some(SongTransport {
            timeline: true,
            ..Default::default()
        });
    }
}

/// Place one clip: an edit of its track, so its owner's to make.
pub(super) fn place(project: &mut Project, author: &Author, p: Placement) -> Result<(), Refusal> {
    let (track, _) = project.clip(p.clip).ok_or(Refusal::NoClip(p.clip))?;
    writable(project, author, track, Some(p.clip))?;
    insert(project, p)
}

fn insert(project: &mut Project, p: Placement) -> Result<(), Refusal> {
    if p.len == 0 || p.start.checked_add(p.len).is_none() {
        return invalid("a placement needs a positive length within the timeline");
    }
    let (track, _) = project.clip(p.clip).ok_or(Refusal::NoClip(p.clip))?;
    let at = track
        .timeline
        .partition_point(|other| other.start < p.start);
    if (at > 0 && track.timeline[at - 1].end() > p.start)
        || track
            .timeline
            .get(at)
            .is_some_and(|other| other.start < p.end())
    {
        return invalid("placements on a track cannot overlap");
    }
    let id = track.id;
    let track = project
        .tracks
        .iter_mut()
        .find(|t| t.id == id)
        .expect("clip's track exists");
    Arc::make_mut(track).timeline.insert(at, p);
    Ok(())
}

pub(super) fn append(
    project: &mut Project,
    author: &Author,
    id: SceneId,
    bars: u16,
) -> Result<(), Refusal> {
    let scene = project.scene(id).ok_or(Refusal::NoScene(id))?;
    if bars == 0 || scene.clips.is_empty() {
        return invalid("a section needs at least one clip and one bar");
    }
    let bar = project.tempo.bar_ticks();
    let start = project
        .timeline_end()
        .div_ceil(bar)
        .checked_mul(bar)
        .ok_or_else(|| Refusal::Invalid("the timeline is full".into()))?;
    let len = u32::from(bars)
        .checked_mul(bar)
        .ok_or_else(|| Refusal::Invalid("the section exceeds the timeline".into()))?;
    // Arranging a whole section is the Producer's work, also on tracks the
    // players own; see `arrangeable`.
    let clips: Vec<_> = scene.clips.values().copied().collect();
    for clip in clips {
        let (track, _) = project.clip(clip).ok_or(Refusal::NoClip(clip))?;
        arrangeable(project, author, track, Some(clip))?;
        insert(project, Placement { clip, start, len })?;
    }
    Ok(())
}
