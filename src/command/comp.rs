//! Record immutable passes. Playback uses the clip's ordinary notes and MIDI.
use std::{collections::BTreeMap, sync::Arc};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MAX_CLIP_TICKS, NoteSpec, Refusal, check, invalid, make_note, sort_notes};
use crate::model::{
    Clip, ClipId, Comp, MidiEvent, MidiLane, MidiPoint, MidiShape, Note, Pick, Take, TakeId,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TakeSpec {
    pub notes: Vec<NoteSpec>,
    pub midi: Vec<MidiEvent>,
}

impl TakeSpec {
    pub(crate) fn materialize_notes(&self, len: u32) -> Result<Vec<Note>, Refusal> {
        let mut notes = Vec::with_capacity(self.notes.len());
        for (note, id) in self.notes.iter().zip(1..) {
            let mut note = make_note(note, id, len)?;
            note.len = note.len.min(len - note.start);
            notes.push(note);
        }
        sort_notes(&mut notes);
        for (note, id) in notes.iter_mut().zip(1..) {
            note.id = id;
        }
        Ok(notes)
    }
}

fn check_midi(events: &[MidiEvent], len: u32) -> Result<(), String> {
    check::midi(events)?;
    if events.last().is_some_and(|e| e.point.tick >= len) {
        return Err("a recorded MIDI event is past the end of its take".into());
    }
    Ok(())
}

pub(super) fn record(
    id: ClipId,
    name: &str,
    len: u32,
    passes: &[TakeSpec],
) -> Result<Clip, Refusal> {
    if !(1..=MAX_CLIP_TICKS).contains(&len) {
        return invalid(format!("a take needs 1 to {MAX_CLIP_TICKS} ticks"));
    }
    let mut takes = Vec::with_capacity(passes.len());
    for (spec, number) in passes.iter().zip(1..) {
        let notes = spec.materialize_notes(len)?;
        let mut midi = spec.midi.clone();
        midi.sort_unstable_by_key(MidiEvent::order);
        check_midi(&midi, len).map_err(Refusal::Invalid)?;
        takes.push(Take {
            id: TakeId(number),
            notes: Arc::new(notes),
            midi: Arc::new(midi),
        });
    }
    let Some(last) = takes.last() else {
        return invalid("a recording needs at least one take");
    };
    Ok(Clip {
        allocation: Default::default(),
        id,
        name: name.to_owned(),
        len,
        next_note: last.notes.len() as u32 + 1,
        notes: last.notes.clone(),
        midi: last.midi.clone(),
        comp: Some(Arc::new(Comp {
            takes,
            picks: Vec::new(),
        })),
        automation: Vec::new(),
    })
}

fn source(clip: &Clip, take: TakeId) -> Result<&Comp, Refusal> {
    let Some(comp) = clip.comp.as_deref() else {
        return invalid(format!("{} has no takes", clip.id));
    };
    if comp.take(take).is_none() {
        return invalid(format!("{} has no take {}", clip.id, take.0));
    }
    Ok(comp)
}

pub(super) fn audition(
    project: &crate::model::Project,
    perf: &mut crate::model::Performance,
    author: &super::Author,
    clip: ClipId,
    take: Option<TakeId>,
    at_tick: u64,
) -> Result<(), Refusal> {
    if author.automated() {
        return invalid("only the user may audition a take");
    }
    let Some(take) = take else {
        if perf.audition.is_none_or(|a| a.clip != clip) {
            return invalid("that clip is not being auditioned");
        }
        perf.end_audition();
        return Ok(());
    };
    if perf.record.is_some() || perf.recording() {
        return invalid(
            "finish recording and disarm the Studio recording track before auditioning",
        );
    }
    let (track, c) = project.clip(clip).ok_or(Refusal::NoClip(clip))?;
    source(c, take)?;
    if !track.mix.audible(project.tracks.iter().any(|t| t.mix.solo)) {
        return invalid("unmute the track or clear the other solos to audition it");
    }
    perf.audition = Some(crate::model::Audition {
        track: track.id,
        clip,
        take,
        launch: if perf.playing { at_tick } else { 0 },
        resume: perf.audition.map_or(perf.playing, |a| a.resume),
    });
    perf.playing = true;
    Ok(())
}

pub(super) fn pick(clip: &Clip, take: TakeId, from: u32, to: u32) -> Result<Clip, Refusal> {
    let old = source(clip, take)?;
    if from >= to || to > clip.len {
        return invalid(format!(
            "pick a nonempty range within the clip's {} ticks",
            clip.len
        ));
    }
    let newest = old.takes.last().unwrap().id;
    let mut comp = Comp {
        takes: old.takes.clone(),
        picks: Vec::new(),
    };
    let mut push = |range: Pick| {
        if range.from >= range.to || range.take == newest {
            return;
        }
        if let Some(last) = comp.picks.last_mut()
            && last.to == range.from
            && last.take == range.take
        {
            last.to = range.to;
        } else {
            comp.picks.push(range);
        }
    };
    for &p in old.picks.iter().take_while(|p| p.from < from) {
        push(Pick {
            to: p.to.min(from),
            ..p
        });
    }
    push(Pick { take, from, to });
    for &p in old.picks.iter().filter(|p| p.to > to) {
        push(Pick {
            from: p.from.max(to),
            ..p
        });
    }
    if comp.picks == old.picks {
        return Ok(clip.clone());
    }
    update(clip, comp)
}

pub(super) fn delete(clip: &Clip, take: TakeId) -> Result<Clip, Refusal> {
    let mut comp = source(clip, take)?.clone();
    if comp.takes.len() == 1 {
        return invalid("flatten the comp to keep its last take or remove the clip");
    }
    comp.takes.retain(|t| t.id != take);
    let newest = comp.takes.last().unwrap().id;
    comp.picks.retain(|p| p.take != take && p.take != newest);
    update(clip, comp)
}

fn update(clip: &Clip, comp: Comp) -> Result<Clip, Refusal> {
    let (mut notes, midi) =
        assemble(&comp, clip.len, usize::MAX, usize::MAX).map_err(Refusal::Invalid)?;
    // A held edit must not address a different note after flattening.
    let mut next = clip.next_note;
    for n in &mut notes {
        n.id = next;
        next = next
            .checked_add(1)
            .filter(|id| *id <= check::ID_MAX)
            .ok_or_else(|| Refusal::Invalid("no more note IDs in this clip".into()))?;
    }
    Ok(Clip {
        next_note: next,
        notes: Arc::new(notes),
        midi: Arc::new(midi),
        comp: Some(Arc::new(comp)),
        ..clip.clone()
    })
}

/// Group by pass so long sustains spanning several picks are cut at both edges,
/// without scanning a complete recording for every slice.
fn assemble(
    comp: &Comp,
    len: u32,
    max_notes: usize,
    max_midi: usize,
) -> Result<(Vec<Note>, Vec<MidiEvent>), String> {
    let mut parts = BTreeMap::<_, Vec<_>>::new();
    for r in comp.ranges(len) {
        parts.entry(r.take).or_default().push(r);
    }
    let mut notes = Vec::new();
    let mut midi = Vec::new();
    for take in &comp.takes {
        let Some(ranges) = parts.get(&take.id) else {
            continue;
        };
        for note in take.notes.iter() {
            let end = note.start + note.len;
            let first = ranges.partition_point(|r| r.to <= note.start);
            for r in ranges[first..].iter().take_while(|r| r.from < end) {
                if notes.len() == max_notes {
                    return Err("more notes in the takes than in the clip".into());
                }
                let start = note.start.max(r.from);
                notes.push(Note {
                    start,
                    len: end.min(r.to) - start,
                    ..*note
                });
            }
        }
        if ranges[0].to - ranges[0].from == len {
            midi.extend_from_slice(&take.midi);
        } else {
            let lanes = MidiEvent::lanes(&take.midi);
            for r in ranges {
                super::midi_lane::append_slice(&mut midi, &lanes, r.from, r.to - r.from, r.from);
                if midi.len() > max_midi {
                    return Err("more MIDI events in the takes than in the clip".into());
                }
            }
        }
    }
    sort_notes(&mut notes);
    midi.sort_unstable_by_key(MidiEvent::order);
    release_cuts(comp, len, &mut midi);
    Ok((notes, midi))
}

/// A cut can discard the pedal-up or centred wheel that ended a gesture.
/// Preserve a value from the incoming pass, including at the loop seam.
fn release_cuts(comp: &Comp, len: u32, events: &mut Vec<MidiEvent>) {
    if comp.picks.is_empty() || events.is_empty() {
        return;
    }
    let before = events.len();
    for (lane, points) in MidiEvent::lanes(events) {
        let threshold = match lane {
            MidiLane::PitchBend => 1,
            MidiLane::Control { controller } if crate::model::routing::is_pedal(controller) => 64,
            _ => continue,
        };
        for r in comp.ranges(len) {
            let end = points.partition_point(|p| p.tick < r.to);
            let Some(p) = points[..end].last() else {
                continue;
            };
            if p.tick < r.from || p.value.abs() < threshold {
                continue;
            }
            let (tick, next) = if r.to == len { (0, 0) } else { (r.to, end) };
            if points.get(next).is_none_or(|p| p.tick != tick) {
                events.push(MidiEvent {
                    lane,
                    point: MidiPoint::new(tick, 0, MidiShape::Step),
                });
            }
        }
    }
    if before != events.len() {
        events.sort_unstable_by_key(MidiEvent::order);
    }
}

pub(super) fn check(clip: &Clip, comp: &Comp) -> Result<(), String> {
    let Some(last) = comp.takes.last() else {
        return Err("no takes in a comp".into());
    };
    if clip.len > MAX_CLIP_TICKS || !comp.takes.iter().map(|t| t.id).is_sorted_by(|a, b| a < b) {
        return Err("invalid length or take order".into());
    }
    for take in &comp.takes {
        if take.id.0 == 0 {
            return Err("take numbers start at one".into());
        }
        if !take.notes.iter().map(|n| (n.start, n.pitch)).is_sorted() {
            return Err("notes in a take must be sorted".into());
        }
        for (note, id) in take.notes.iter().zip(1..) {
            check::note(note, clip.len)?;
            if note.id != id || note.len > clip.len - note.start {
                return Err("invalid note id or length in a take".into());
            }
        }
        check_midi(&take.midi, clip.len)?;
    }
    let mut at = 0;
    for p in &comp.picks {
        if p.from < at
            || p.from >= p.to
            || p.to > clip.len
            || p.take == last.id
            || comp.takes.binary_search_by_key(&p.take, |t| t.id).is_err()
        {
            return Err("invalid or overlapping take ranges".into());
        }
        at = p.to;
    }
    let (mut notes, midi) = assemble(comp, clip.len, clip.notes.len(), clip.midi.len())?;
    let first = clip
        .next_note
        .checked_sub(notes.len() as u32)
        .filter(|n| *n > 0)
        .ok_or("invalid note ids in a comp")?;
    for (n, id) in notes.iter_mut().zip(first..) {
        n.id = id;
    }
    if notes != *clip.notes || midi != *clip.midi {
        return Err("clip content differs from its takes".into());
    }
    Ok(())
}
