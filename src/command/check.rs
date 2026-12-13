//! What a project must satisfy to become the session without having come
//! through the commands: a file read from disk.
//!
//! The commands keep these rules one edit at a time.  [`check`] holds a
//! whole project to those of them that the rest of the app relies on:
//! lookups take the first match of an id, edits expect what they just
//! found, and playback divides by lengths and indexes fixed tables.  What
//! is merely untidy (a lock on something that is gone) is not refused.

use std::collections::BTreeSet;

use super::{BRIEF_MAX, STYLE_MAX};
use crate::model::{Clip, Insert, MAX_INSERTS, Note, Project, StripMix, Tempo, Track};

/// Whether `project` keeps the rules; if not, the first one it breaks.
pub fn check(project: &Project) -> Result<(), String> {
    ids(project)?;
    project.checked_tree()?;
    tempo(&project.tempo)?;
    let mut last = 0;
    for change in &project.tempo_changes {
        if change.tick <= last || !(20.0..=400.0).contains(&change.bpm) {
            return Err(format!(
                "tempo changes come after the start, one a tick, in order, at 20 to 400 BPM: \
                 not {} BPM at tick {}",
                change.bpm, change.tick
            ));
        }
        last = change.tick;
    }
    let mut last = 1;
    for change in &project.meter_changes {
        let signature = Tempo {
            num: change.num,
            den: change.den,
            ..project.tempo
        };
        if change.bar <= last || tempo(&signature).is_err() {
            return Err(format!(
                "meter changes come after bar 1, one a bar, in order, in a time signature: \
                 not {}/{} at bar {}",
                change.num, change.den, change.bar
            ));
        }
        last = change.bar;
    }
    for track in &project.tracks {
        self::track(project, track).map_err(|why| format!("{}: {why}", track.id))?;
    }
    for bus in &project.buses {
        strip(&bus.mix, &bus.inserts, false).map_err(|why| format!("{}: {why}", bus.id))?;
    }
    gain(project.master.gain).map_err(|why| format!("the master: {why}"))?;
    chain(&project.master.inserts, false).map_err(|why| format!("the master: {why}"))?;
    for scene in &project.scenes {
        for (track, clip) in &scene.clips {
            let on_track = project
                .track(*track)
                .is_some_and(|t| t.clips.iter().any(|c| c.id == *clip));
            if !on_track {
                return Err(format!("scene {}: {clip} is not on {track}", scene.id.0));
            }
        }
    }
    for slot in &project.song.slots {
        if slot.bars == 0 || project.scene(slot.scene).is_none() {
            let scene = slot.scene.0;
            return Err(format!(
                "the song needs a scene that exists and a bar, not scene {scene}"
            ));
        }
    }
    if project.loop_region.is_some_and(|l| l.end <= l.start) {
        return Err("the loop end must follow the start".into());
    }
    // Markers as their commands keep them: named, in order of tick, then id.
    if let Some(m) = project.markers.iter().find(|m| m.name.trim().is_empty()) {
        return Err(format!("{} needs a name", m.id));
    }
    if let Some(pair) = project
        .markers
        .windows(2)
        .find(|pair| (pair[1].tick, pair[1].id) <= (pair[0].tick, pair[0].id))
    {
        let (before, after) = (&pair[0], &pair[1]);
        return Err(format!(
            "markers come in order of their ticks, then ids: {} at tick {} follows {} at tick {}",
            after.id, after.tick, before.id, before.tick
        ));
    }
    for m in &project.modulators {
        m.modulator.check(m.target)?;
    }
    for route in &project.routes {
        route
            .check()
            .map_err(|why| format!("{}: {why}", route.id))?;
    }
    for binding in &project.bindings {
        binding
            .check()
            .map_err(|why| format!("{}: {why}", binding.id))?;
    }
    if project.brief.chars().count() > BRIEF_MAX {
        return Err(format!("the brief is limited to {BRIEF_MAX} characters"));
    }
    if let Some(key) = project.key {
        key.check()?;
    }
    if let Some((player, _)) = project
        .styles
        .iter()
        .find(|(player, style)| player.is_empty() || style.chars().count() > STYLE_MAX)
    {
        return Err(format!(
            "the style of \"{player}\" needs a name and at most {STYLE_MAX} characters"
        ));
    }
    project.signal_layers()?;
    Ok(())
}

/// How far a file's id counters may be: the commands count up from there
/// without running over.
pub(super) const ID_MAX: u32 = u32::MAX / 2;

/// Every id is handed out once by the one counter, so each is unique and
/// below `next_id`: otherwise the next thing made would share an id.
fn ids(project: &Project) -> Result<(), String> {
    if project.next_id > ID_MAX {
        return Err(format!("the next id is above {ID_MAX}"));
    }
    let inserts = |list: &[Insert]| list.iter().map(|i| (i.id.0, i.id.to_string())).collect();
    let mut all: Vec<(u32, String)> = inserts(&project.master.inserts);
    for track in &project.tracks {
        all.push((track.id.0, track.id.to_string()));
        all.extend(track.clips.iter().map(|c| (c.id.0, c.id.to_string())));
        all.append(&mut inserts(&track.inserts));
    }
    for bus in &project.buses {
        all.push((bus.id.0, bus.id.to_string()));
        all.append(&mut inserts(&bus.inserts));
    }
    all.extend(
        project
            .scenes
            .iter()
            .map(|s| (s.id.0, format!("scene {}", s.id.0))),
    );
    all.extend(project.routes.iter().map(|r| (r.id.0, r.id.to_string())));
    all.extend(project.bindings.iter().map(|b| (b.id.0, b.id.to_string())));
    all.extend(project.markers.iter().map(|m| (m.id.0, m.id.to_string())));
    let mut seen = BTreeSet::new();
    for (id, what) in all {
        if id >= project.next_id {
            return Err(format!(
                "{what} is not below the next id, {}",
                project.next_id
            ));
        }
        if !seen.insert(id) {
            return Err(format!("the id of {what} is used twice"));
        }
    }
    Ok(())
}

fn tempo(tempo: &Tempo) -> Result<(), String> {
    let Tempo {
        bpm,
        num,
        den,
        swing,
    } = *tempo;
    if !(20.0..=400.0).contains(&bpm) {
        return Err(format!("tempo {bpm} is outside 20..=400 BPM"));
    }
    if !(1..=32).contains(&num) || ![1, 2, 4, 8, 16].contains(&den) {
        return Err(format!("{num}/{den} is not a time signature"));
    }
    if !(0.0..=1.0).contains(&swing) {
        return Err(format!("swing {swing} is outside 0..=1"));
    }
    Ok(())
}

fn gain(gain: f32) -> Result<(), String> {
    if (0.0..=2.0).contains(&gain) {
        Ok(())
    } else {
        Err(format!("a gain must be in 0..=2, not {gain}"))
    }
}

fn chain(inserts: &[Insert], track: bool) -> Result<(), String> {
    if inserts.len() > MAX_INSERTS {
        return Err(format!("a chain holds at most {MAX_INSERTS} inserts"));
    }
    for (index, insert) in inserts.iter().enumerate() {
        if insert.midi_effect {
            if !track {
                return Err("only a track can have MIDI effects".into());
            }
            if index > 0 && !inserts[index - 1].midi_effect {
                return Err("MIDI effects must precede audio effects".into());
            }
        }
    }
    Ok(())
}

fn strip(mix: &StripMix, inserts: &[Insert], track: bool) -> Result<(), String> {
    gain(mix.gain)?;
    if !(-1.0..=1.0).contains(&mix.pan) {
        return Err(format!("pan {} is outside -1..=1", mix.pan));
    }
    chain(inserts, track)
}

fn track(project: &Project, track: &Track) -> Result<(), String> {
    track.check_kind()?;
    Track::check_color(track.color)?;
    strip(&track.mix, &track.inserts, true)?;
    if super::drum_map(&track.drums)? != track.drums {
        return Err("its drum map is not in pitch order".into());
    }
    if let Some(out) = track.midi_out.as_ref().filter(|out| out.channel > 15) {
        return Err(format!("MIDI channel {} is outside 0..=15", out.channel));
    }
    for send in &track.sends {
        gain(send.level)?;
        if project.bus(send.bus).is_none() {
            return Err(format!("it sends to {}, which is not there", send.bus));
        }
    }
    for clip in &track.clips {
        self::clip(project, track, clip).map_err(|why| format!("{}: {why}", clip.id))?;
    }
    if !track
        .automation_lanes
        .is_sorted_by(|a, b| a.target < b.target)
    {
        return Err("Timeline lanes must be in target order with no duplicates".into());
    }
    for lane in &track.automation_lanes {
        lane.check(track)?;
    }
    // Placements are looked up by position: in order, apart, of this track.
    let mut end = 0;
    for p in &track.timeline {
        let fits = p.len > 0 && p.start >= end && p.start.checked_add(p.len).is_some();
        if !fits || !track.clips.iter().any(|c| c.id == p.clip) {
            return Err(format!(
                "the placement of {} at tick {} does not fit",
                p.clip, p.start
            ));
        }
        end = p.end();
    }
    Ok(())
}

fn clip(project: &Project, track: &Track, clip: &Clip) -> Result<(), String> {
    // An imported MIDI file's clip is as long as the file, so only a
    // length of nothing is refused: playback divides by it.
    if clip.len == 0 {
        return Err("it has no length".into());
    }
    if let Some(audio) = &clip.audio {
        audio.check(clip.len)?;
        if !clip.notes.is_empty() || !clip.midi.is_empty() || clip.comp.is_some() {
            return Err("an audio clip cannot contain MIDI or MIDI takes".into());
        }
    }
    if clip.next_note > ID_MAX {
        return Err(format!("the next note id is above {ID_MAX}"));
    }
    let mut ids = BTreeSet::new();
    for note in clip.notes.iter() {
        self::note(note, clip.len)?;
        if note.id >= clip.next_note || !ids.insert(note.id) {
            return Err(format!(
                "note id {} is used twice or not below the next one",
                note.id
            ));
        }
    }
    // As with parameter automation, shortening a loop retains later points.
    midi(&clip.midi)?;
    if let Some(comp) = &clip.comp {
        super::comp::check(clip, comp)?;
    }
    for lane in &clip.automation {
        // Removing an insert leaves its lane dormant. Its ID is never reused.
        if let Some(insert) = lane.target.insert
            && !track.inserts.iter().any(|i| i.id == insert)
            && (insert.0 >= project.next_id || project.insert(insert).is_some())
        {
            return Err(format!("it automates {insert}, which is not on its track"));
        }
        // Shortening a clip keeps later points: they still shape the ramp inside the loop.
        let rising = lane
            .points
            .windows(2)
            .all(|pair| pair[0].tick < pair[1].tick);
        if !rising {
            return Err("its automation points must rise in time".into());
        }
    }
    Ok(())
}

pub(super) fn midi(events: &[crate::model::MidiEvent]) -> Result<(), String> {
    for event in events {
        event.lane.check()?;
        event.lane.check_point(event.point)?;
    }
    if !events.windows(2).all(|p| p[0].order() < p[1].order()) {
        return Err(
            "MIDI points must be in playback order with one value per lane and tick".into(),
        );
    }
    Ok(())
}

/// The same limits as a note written through a command.
pub(super) fn note(note: &Note, clip_len: u32) -> Result<(), String> {
    let Note {
        pitch,
        vel,
        prob,
        ratchet,
        cond,
        ..
    } = *note;
    let ok = pitch <= 127
        && (1..=127).contains(&vel)
        && (0.0..=1.0).contains(&prob)
        && (1..=8).contains(&ratchet)
        && (1..=16).contains(&cond.b)
        && (1..=cond.b).contains(&cond.a)
        && note.len > 0
        && note.start < clip_len;
    if ok {
        Ok(())
    } else {
        Err(format!(
            "note {} is outside what a note may be: {note:?}",
            note.id
        ))
    }
}
