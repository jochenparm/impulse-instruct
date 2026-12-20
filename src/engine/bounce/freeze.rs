//! An in-place render uses the same helpers and the same compensated stem
//! as export. Leave levels, routing and mix automation on the live strip.
use super::{FRAME_EPSILON, Job, ListenPoint, Seed, Studio, render, ticks_per_sample};
use crate::command::Session;
use crate::model::{
    Active, AudioClip, Frozen, LaneTarget, SongTransport, TimelinePrint, TrackId, audio::MediaRef,
    tempo,
};
use crate::model::{ClipId, Performance, Project, StripRef};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

// Follow only audible signal paths back to the tracks that can drive this
// track's processors. Groups and returns can themselves be keys.
fn inputs(project: &Project, target: TrackId) -> Result<BTreeSet<TrackId>, String> {
    let mut needed = BTreeSet::from([StripRef::Track { track: target }]);
    let mut sources = BTreeSet::new();
    for strip in project.signal_layers()?.into_iter().rev().flatten() {
        if let StripRef::Track { track } = strip {
            let t = project.track(track).ok_or("missing sidechain source")?;
            if !needed.contains(&strip)
                && !t
                    .parent
                    .is_some_and(|track| needed.contains(&StripRef::Track { track }))
                && !t
                    .sends
                    .iter()
                    .any(|s| needed.contains(&StripRef::Bus { bus: s.bus }))
            {
                continue;
            }
            if t.is_group() {
                // Its children will be visited later, even when reached via a send.
                needed.insert(strip);
            } else if track != target {
                sources.insert(track);
            }
            if t.frozen.is_some() {
                continue;
            }
        } else if !needed.contains(&strip) {
            continue;
        }
        for insert in project.inserts(strip).unwrap_or_default() {
            if let Some(key) = insert.sidechain
                && key.enabled
                && !insert.bypass
            {
                needed.insert(key.source);
            }
        }
    }
    Ok(sources)
}

fn check_inputs(
    project: &Project,
    sources: &BTreeSet<TrackId>,
    target: TrackId,
    clip: Option<ClipId>,
    perf: &Performance,
) -> Result<(), String> {
    for &track in sources {
        let t = project.track(track).ok_or("missing sidechain source")?;
        let absent = |id: ClipId| {
            t.clips
                .iter()
                .find(|c| c.id == id)
                .is_none_or(|c| t.playback_audio(c).is_some_and(|a| a.media.pcm().is_none()))
        };
        let missing = if let Some(id) = clip {
            let mut selected = project
                .scenes
                .iter()
                .filter(|s| s.clips.get(&target) == Some(&id))
                .map(|s| s.clips.get(&track).copied());
            let first = selected.next().flatten();
            if selected.any(|c| c != first) {
                return Err(format!(
                    "This clip uses different sidechain clips from {} across Scenes. Duplicate it before rendering.",
                    t.name
                ));
            }
            first
                .or_else(|| perf.active.get(&track).map(|a| a.clip))
                .is_some_and(absent)
        } else if let Some(frozen) = &t.frozen {
            frozen
                .timeline
                .as_ref()
                .is_some_and(|p| p.audio.media.pcm().is_none())
        } else {
            t.timeline.iter().any(|p| absent(p.clip))
        };
        if missing {
            return Err(format!(
                "Locate the missing sidechain audio on {} before rendering.",
                t.name
            ));
        }
    }
    Ok(())
}

pub(crate) fn render_track(
    source: &Session,
    track: TrackId,
    studio: &Studio,
    rate: u32,
    seeds: Vec<Seed>,
) -> Result<Arc<Frozen>, String> {
    let owner = source.project.track(track).ok_or("the track is gone")?;
    let keys = inputs(&source.project, track)?;
    if !keys.is_empty() {
        let check = |clip| check_inputs(&source.project, &keys, track, clip, &source.perf);
        if !owner.timeline.is_empty() {
            check(None)?;
        }
        for clip in &owner.clips {
            check(Some(clip.id))?;
        }
    }
    let mut session = source.clone();
    session.perf = Default::default();
    for t in &mut session.project.tracks {
        let t = Arc::make_mut(t);
        t.mix.solo = false;
        if t.id == track {
            t.mix = Default::default();
            t.automation_lanes
                .retain(|l| matches!(l.target, LaneTarget::Parameter { .. }));
        }
    }
    // A group mute shouldn't silence the stem we are printing.
    let mut parent = owner.parent;
    while let Some(id) = parent {
        let group = session
            .project
            .tracks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or("missing group")?;
        Arc::make_mut(group).mix.mute = false;
        parent = group.parent;
    }
    let mut job = Job {
        session,
        from: 0,
        to: 0,
        tail: 0.,
        sample_rate: rate,
        stems: vec![ListenPoint::Track(track)],
        seeds,
        presets: Vec::new(),
    };
    let stem = |job: &Job| {
        let seconds = tempo::seconds_between(
            &job.session.project.tempo_changes,
            job.session.project.tempo.bpm,
            0.,
            job.to as f64,
        ) + f64::from(job.tail);
        if crate::audio::stereo_header(rate, (seconds * f64::from(rate)).ceil() as usize).is_none()
        {
            return Err("this track exceeds the WAV size limit".to_owned());
        }
        let mut out = render(job, &studio.helper, &studio.registry, &|_| {})?;
        Ok(out.stems.pop().ok_or("missing track stem")?.1)
    };

    let timeline = if let Some(last) = owner.timeline.last() {
        job.to = u64::from(last.end());
        job.tail = super::TAIL;
        job.session.perf.song = Some(SongTransport {
            timeline: true,
            ..Default::default()
        });
        let mut frames = stem(&job)?;
        // Do not extend the arrangement with silent padding.
        let end = frames
            .len()
            .saturating_sub((rate as f32 * super::TAIL) as usize);
        let release = frames[end..]
            .iter()
            .rposition(|f| f[0] != 0. || f[1] != 0.)
            .map_or(0, |i| i + 1);
        frames.truncate(end + release);
        let len = tempo::tick_after(
            &source.project.tempo_changes,
            source.project.tempo.bpm,
            job.to as f64,
            release as f64 / f64::from(rate),
        )
        .ceil() as u32;
        let mut audio = AudioClip::new(MediaRef::recorded(rate, frames)?);
        audio.looped = false;
        Some(TimelinePrint {
            len,
            audio: Arc::new(audio),
        })
    } else {
        None
    };

    // Each Scene launch starts at zero at the session's base tempo. Include
    // the other slots of that Scene so a keyed plugin hears its source.
    job.tail = 0.;
    let project = &mut job.session.project;
    project.tempo_changes.clear();
    project.meter_changes.clear();
    for t in &mut project.tracks {
        let t = Arc::make_mut(t);
        t.timeline.clear();
        t.automation_lanes.clear();
        if let Some(frozen) = &mut t.frozen {
            Arc::make_mut(frozen).timeline = None;
        }
    }
    job.session.perf.song = None;
    let step = ticks_per_sample(project.tempo.bpm, f64::from(rate));
    let mut clips = BTreeMap::new();
    for clip in &owner.clips {
        let active = &mut job.session.perf.active;
        active.clone_from(&source.perf.active);
        if let Some(scene) = source
            .project
            .scenes
            .iter()
            .find(|s| s.clips.get(&track) == Some(&clip.id))
        {
            for (&id, &clip) in &scene.clips {
                active.insert(id, Active { clip, launch: 0 });
            }
        }
        active.insert(
            track,
            Active {
                clip: clip.id,
                launch: 0,
            },
        );
        // Audio repeats at the trim or warped boundary. Render through the
        // enclosing tick, then remove its padding before it becomes audible.
        let cycle = clip.audio.as_ref().map(|audio| match audio.warped() {
            Some(map) => (map.ticks / step - FRAME_EPSILON).ceil().max(1.) as usize,
            None => audio.region(rate).len(),
        });
        job.to = cycle.map_or(u64::from(clip.len), |n| (n as f64 * step).ceil() as u64);
        let mut frames = stem(&job)?;
        if let Some(size) = cycle {
            if frames.len() < size {
                return Err("the render ended before the clip's audio".into());
            }
            frames.truncate(size);
        }
        let mut audio = AudioClip::new(MediaRef::recorded(rate, frames)?);
        audio.looped = clip.audio.as_ref().is_none_or(|a| a.looped);
        clips.insert(clip.id, Arc::new(audio));
    }
    Ok(Arc::new(Frozen {
        allocation: Arc::default(),
        clips,
        timeline,
    }))
}
