//! Only a musician can choose inputs or start and end a pass.
use super::{Author, Command, Performance, Project, Refusal, invalid, writable, writable_track};
use crate::model::{Active, PPQ, ScenePass, Slot, SongTransport, TimelinePass, TimelineRecord};
use crate::sequencer::song::{SongPlay, active_with_offset};
use std::sync::Arc;

fn recording_inputs(perf: &mut Performance) -> &mut crate::model::Arming {
    if let Some(id) = perf.record.take() {
        perf.arming.tracks.insert(id);
    }
    &mut perf.arming
}

pub(super) fn apply(
    project: &Project,
    perf: &mut Performance,
    cmd: &Command,
    author: &Author,
    at_tick: u64,
) -> Result<(), Refusal> {
    if author.automated() {
        return invalid("only the user may arm or disarm a track or control recording");
    }
    if let Command::Record { track: Some(track) }
    | Command::ArmTrack { track, armed: true }
    | Command::SetAudioInput {
        track,
        input: Some(_),
    }
    | Command::SetRecordInput { track, .. } = cmd
        && project.track(*track).is_some_and(|t| t.frozen.is_some())
    {
        return invalid("unfreeze the track before selecting an input or arming it");
    }
    if perf.audition.is_some() {
        return invalid("stop auditioning the take before changing recording controls");
    }
    if matches!(cmd, Command::RecordScene { scene: None }) {
        perf.scene_pass = None;
        return Ok(());
    }
    if matches!(cmd, Command::RecordTimeline { start: None }) {
        perf.timeline_pass = None;
        return Ok(());
    }
    if perf.timeline_pass.is_some()
        || perf.scene_pass.is_some()
        || (perf.recording() && !matches!(cmd, Command::Record { .. }))
    {
        return invalid("stop the current take before changing recording inputs");
    }
    match cmd {
        Command::Record { track } => {
            if let Some(track) = track
                && !writable_track(project, author, *track)?.is_midi()
            {
                return invalid("choose a MIDI track for MIDI recording");
            }
            perf.record = *track;
            perf.arming.tracks.clear();
        }
        Command::ArmTrack { track, armed } => {
            let owner = writable_track(project, author, *track)?;
            let arming = recording_inputs(perf);
            if owner.is_group() {
                return invalid("a group cannot be armed");
            }
            if *armed && owner.is_audio() && !arming.audio.contains_key(track) {
                return invalid("choose an audio input before arming this track");
            }
            if *armed {
                arming.tracks.insert(*track);
            } else {
                arming.tracks.remove(track);
            }
        }
        Command::SetRecordInput { track, input } => {
            use crate::model::{RecordInput, routing::MAX_NAME};
            if !writable_track(project, author, *track)?.is_midi() {
                return invalid("choose a MIDI track for MIDI recording");
            }
            let arming = recording_inputs(perf);
            if let RecordInput::Port { name } = input
                && (name.trim().is_empty() || name.len() > MAX_NAME)
            {
                return invalid(format!(
                    "a MIDI input needs a name of 1 to {MAX_NAME} bytes"
                ));
            }
            arming.inputs.insert(*track, input.clone());
        }

        Command::SetAudioInput { track, input } => {
            if !writable_track(project, author, *track)?.is_audio() {
                return invalid("choose an audio track for an audio input");
            }
            if let Some(input) = input {
                if input.device.trim().is_empty()
                    || input.device.contains('\0')
                    || input.channel == 0
                    || (input.stereo && input.channel == u16::MAX)
                {
                    return invalid("choose an audio device and a channel starting at 1");
                }
                perf.arming.audio.insert(*track, input.clone());
            } else {
                perf.arming.audio.remove(track);
                perf.arming.tracks.remove(track);
            }
        }
        Command::SetRecordSettings { settings } => {
            if settings
                .grid
                .is_some_and(|grid| grid == 0 || grid > 4 * PPQ)
            {
                return invalid("choose an input grid from one tick to a whole note");
            }
            perf.arming.settings = *settings;
        }
        Command::RecordTimeline {
            start: Some(options),
        } => {
            timeline(project, perf, author, at_tick, *options)?;
        }
        Command::RecordScene { scene: Some(scene) } => {
            let row = project.scene(*scene).ok_or(Refusal::NoScene(*scene))?;
            if !perf.has_armed() {
                return invalid("arm at least one track before recording");
            }
            if let Some(id) = perf.record.take() {
                perf.arming.tracks.insert(id);
            }
            let song = perf
                .song
                .as_ref()
                .and_then(|transport| SongPlay::compile(project, transport, &project.track_tree()));
            let mut slots = std::collections::BTreeMap::new();
            for id in perf.arming.tracks.iter().copied() {
                let track = writable_track(project, author, id)?;
                let playing = if let Some(&clip) = row.clips.get(&id) {
                    writable(project, author, track, Some(clip))?;
                    let Some((active, offset)) =
                        active_with_offset(song.as_ref(), perf, id, at_tick)
                            .filter(|(a, _)| a.clip == clip && perf.playing && a.launch <= at_tick)
                    else {
                        return invalid(format!(
                            "launch {}’s clip first or choose an empty slot",
                            track.name
                        ));
                    };
                    let (_, source) = project.clip(clip).ok_or(Refusal::NoClip(clip))?;
                    if source.comp.is_some() {
                        return invalid(format!("flatten {clip} before recording into it"));
                    }
                    if track.is_audio() && !perf.arming.settings.replace {
                        return invalid("choose an empty audio slot or enable Replace");
                    }
                    let len = u64::from(source.len);
                    let phase = ((at_tick - active.launch) % len + u64::from(offset)) % len;
                    // Live launches start at clip zero. Keep the current pass in phase.
                    let Some(launch) = active
                        .launch
                        .checked_sub(u64::from(offset) % len)
                        .or_else(|| at_tick.checked_sub(phase))
                    else {
                        return invalid(
                            "launch the trimmed clip from Scenes before recording into it",
                        );
                    };
                    Some((source.clone(), launch))
                } else {
                    None
                };
                slots.insert(
                    id,
                    Slot {
                        owner: track.allocation.clone(),
                        playing,
                    },
                );
            }
            for (id, slot) in &slots {
                perf.take_over(*id);
                if let Some((clip, launch)) = &slot.playing {
                    perf.active.insert(
                        *id,
                        Active {
                            clip: clip.id,
                            launch: *launch,
                        },
                    );
                } else {
                    perf.active.remove(id);
                }
            }
            perf.scene_pass = Some(Arc::new(ScenePass {
                scene: *scene,
                start: at_tick,
                settings: perf.arming.settings,
                new_clip_bar: slots
                    .values()
                    .any(|slot| {
                        slot.playing
                            .as_ref()
                            .is_none_or(|(clip, _)| clip.audio.is_some())
                    })
                    .then(|| project.tempo.bar_ticks()),
                allocation: row.allocation.clone(),
                slots,
            }));
            perf.playing = true;
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn timeline(
    project: &Project,
    perf: &mut Performance,
    author: &Author,
    at_tick: u64,
    options: TimelineRecord,
) -> Result<(), Refusal> {
    if !perf.has_armed() {
        return invalid("arm at least one track before recording");
    }
    if let Some(id) = perf.record.take() {
        perf.arming.tracks.insert(id);
    }
    let TimelineRecord {
        cursor,
        punch_in,
        punch_out,
    } = options;
    let region = project.loop_region;
    let looped = region.is_some() && !project.loop_disabled;
    if (punch_in || punch_out) && region.is_none() {
        return invalid("draw a loop range to punch in or out");
    }
    let mut transport = if perf.playing {
        if perf.song.as_ref().is_some_and(|s| !s.timeline) {
            return invalid("switch to Timeline playback before recording");
        }
        perf.song.clone().unwrap_or_default()
    } else {
        perf.active.clear();
        SongTransport::default()
    };
    transport.timeline = true;
    let start = if perf.playing {
        at_tick
    } else {
        u64::from(cursor)
    };
    let from = if perf.playing {
        SongPlay::compile(project, &transport, &project.track_tree())
            .and_then(|song| song.position(start))
            .and_then(|tick| u32::try_from(tick).ok())
            .ok_or_else(|| Refusal::Invalid("playhead outside the Timeline".into()))?
    } else {
        cursor
    };
    if from == u32::MAX || region.is_some_and(|r| (looped || punch_out) && from >= r.end) {
        return invalid("start recording before the end of the range");
    }
    let mut tracks = std::collections::BTreeMap::new();
    for &id in &perf.arming.tracks {
        tracks.insert(id, writable_track(project, author, id)?.clone());
        transport.overrides.remove(&id);
        perf.active.remove(&id);
    }
    let pass = TimelinePass {
        start,
        from,
        region,
        looped,
        punch_in,
        punch_out,
        grid: perf.arming.settings.grid,
        tracks,
    };
    if let Some(r) = region
        && looped
        && (r.end - r.start > super::MAX_CLIP_TICKS
            || r.start.saturating_sub(pass.first()) > super::MAX_CLIP_TICKS)
    {
        return invalid("shorten the loop or the lead-in to fit a clip");
    }
    perf.timeline_pass = Some(Arc::new(pass));
    perf.song = Some(transport);
    perf.playing = true;
    Ok(())
}
