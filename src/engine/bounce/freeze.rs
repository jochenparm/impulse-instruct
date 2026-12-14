//! An in-place render uses the same helpers and the same compensated stem
//! as export. Leave levels, routing and mix automation on the live strip.
use super::{Job, ListenPoint, Seed, Studio, render};
use crate::command::Session;
use crate::model::{
    Active, AudioClip, Frozen, LaneTarget, SongTransport, TimelinePrint, TrackId, audio::MediaRef,
    tempo,
};
use std::collections::BTreeMap;
use std::sync::Arc;

const RELEASE: f32 = 2.0;

pub(crate) fn render_track(
    source: &Session,
    track: TrackId,
    studio: &Studio,
    rate: u32,
    seeds: Vec<Seed>,
) -> Result<Arc<Frozen>, String> {
    let owner = source.project.track(track).ok_or("the track is gone")?;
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
        job.tail = RELEASE;
        job.session.perf.song = Some(SongTransport {
            timeline: true,
            ..Default::default()
        });
        let mut frames = stem(&job)?;
        // Do not extend the arrangement with silent padding.
        let end = frames
            .len()
            .saturating_sub((rate as f32 * RELEASE) as usize);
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
        job.to = u64::from(clip.len);
        let mut audio = AudioClip::new(MediaRef::recorded(rate, stem(&job)?)?);
        audio.looped = clip.audio.as_ref().is_none_or(|a| a.looped);
        clips.insert(clip.id, Arc::new(audio));
    }
    Ok(Arc::new(Frozen {
        allocation: Arc::default(),
        clips,
        timeline,
    }))
}
