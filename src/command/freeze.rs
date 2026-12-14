//! A freeze changes playback, leaving all source material intact.
use super::{Author, Refusal, invalid, writable, writable_track};
use crate::model::{Frozen, LaneTarget, Performance, Project, Track, TrackId};
use std::sync::Arc;

pub(crate) fn ready(
    project: &Project,
    perf: &Performance,
    author: &Author,
    id: TrackId,
) -> Result<(), Refusal> {
    let track = writable_track(project, author, id)?;
    if track.is_group() || track.clips.is_empty() {
        return invalid("choose a track with clips to render");
    }
    for clip in &track.clips {
        writable(project, author, track, Some(clip.id))?;
    }
    if perf.armed(id) || perf.recording() || perf.writing.is_some() || perf.audition.is_some() {
        return invalid("finish recording or auditioning and disarm the track before rendering it");
    }
    if track.frozen.is_none() {
        if track.is_midi() && track.instrument.as_ref().is_none_or(|i| i.bypass) {
            return invalid("a MIDI track needs an active software instrument to render");
        }
        if track
            .clips
            .iter()
            .any(|clip| clip.audio.as_ref().is_some_and(|a| a.media.pcm().is_none()))
        {
            return invalid("locate the track's missing audio before rendering it");
        }
    }
    Ok(())
}

fn instrument_lanes(t: &Track) -> impl Iterator<Item = &Arc<crate::model::TimelineLane>> {
    t.automation_lanes
        .iter()
        .filter(|l| matches!(l.target, LaneTarget::Parameter { .. }))
}

// Hold just the locked material across an edit, including indirect changes to a
// device's sidechain or modulation. Projects without freezes allocate nothing.
pub(super) struct Locked {
    track: Arc<Track>,
    modulation: Vec<crate::model::Modulation>,
}

pub(super) fn locked(project: &Project) -> Vec<Locked> {
    project
        .tracks
        .iter()
        .filter(|t| t.frozen.is_some())
        .map(|t| Locked {
            track: t.clone(),
            modulation: project
                .modulators
                .iter()
                .filter(|m| m.track == t.id)
                .cloned()
                .collect(),
        })
        .collect()
}

pub(super) fn guard(locked: &[Locked], after: &Project) -> Result<(), Refusal> {
    for Locked {
        track: old,
        modulation,
    } in locked
    {
        let Some(new) = after.track(old.id).filter(|t| t.frozen.is_some()) else {
            continue;
        };
        if old.instrument.as_ref().map(|i| i.instance())
            != new.instrument.as_ref().map(|i| i.instance())
            || old.instrument != new.instrument
            || old
                .inserts
                .iter()
                .map(|i| i.instance())
                .ne(new.inserts.iter().map(|i| i.instance()))
            || old.inserts != new.inserts
            || old.midi_out != new.midi_out
            || old.drums != new.drums
            || old.clips != new.clips
            || old.timeline != new.timeline
            || instrument_lanes(old).ne(instrument_lanes(new))
            || modulation
                .iter()
                .ne(after.modulators.iter().filter(|m| m.track == old.id))
        {
            return invalid(format!(
                "unfreeze {} before editing its material or devices",
                old.id
            ));
        }
    }
    Ok(())
}

pub(super) fn commit(
    mut project: Project,
    perf: &mut Performance,
    author: &Author,
    id: TrackId,
    render: &Arc<Frozen>,
    replace: bool,
) -> Result<Project, Refusal> {
    use crate::model::{ClipId, Placement, TrackKind};
    ready(&project, perf, author, id)?;
    let track = project.track(id).ok_or(Refusal::NoTrack(id))?;
    render.check(track).map_err(Refusal::Invalid)?;
    if render.media().any(|m| m.pcm().is_none()) {
        return invalid("locate all rendered audio first");
    }
    if let Some(old) = &track.frozen
        && (!replace || !Arc::ptr_eq(old, render))
    {
        return invalid("the frozen track changed");
    }
    let next = ClipId(project.next_id);
    if replace {
        if render.timeline.is_some() {
            project.next_id += 1;
        }
        super::remove_param_locks(&mut project, author, id)?;
        project.modulators.retain(|m| m.track != id);
        perf.arming.inputs.remove(&id);
    }
    super::edit_track(project, id, |mut t| {
        if !replace {
            t.frozen = Some(render.clone());
            return Ok(t);
        }
        t.frozen = None;
        t.kind = TrackKind::Audio;
        // A pre-bounce playback snapshot must not acquire the new strip.
        t.allocation = Arc::default();
        t.instrument = None;
        t.midi_out = None;
        t.inserts.clear();
        t.drums.clear();
        t.automation_lanes
            .retain(|l| !matches!(l.target, LaneTarget::Parameter { .. }));
        for clip in &mut t.clips {
            let mut plain = super::empty_clip(clip.id, clip.name.clone(), clip.len);
            plain.audio = Some(render.clips[&clip.id].clone());
            *clip = Arc::new(plain);
        }
        if let Some(print) = &render.timeline {
            let mut audio = super::empty_clip(next, format!("{} · Timeline", t.name), print.len);
            audio.audio = Some(print.audio.clone());
            t.clips.push(Arc::new(audio));
            t.timeline = (0..print.len)
                .step_by(super::MAX_CLIP_TICKS as usize)
                .map(|start| Placement {
                    clip: next,
                    start,
                    offset: start,
                    len: (print.len - start).min(super::MAX_CLIP_TICKS),
                })
                .collect();
        }
        Ok(t)
    })
}
