//! Record immutable passes. Playback uses the clip's ordinary notes and MIDI.
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MAX_CLIP_TICKS, NoteSpec, Refusal, check, invalid, make_note, sort_notes};
use crate::model::{Clip, ClipId, Comp, MidiEvent, Take, TakeId};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TakeSpec {
    pub notes: Vec<NoteSpec>,
    pub midi: Vec<MidiEvent>,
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
        let mut notes = Vec::with_capacity(spec.notes.len());
        for (note, id) in spec.notes.iter().zip(1..) {
            let mut note = make_note(note, id, len)?;
            note.len = note.len.min(len - note.start);
            notes.push(note);
        }
        sort_notes(&mut notes);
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
        comp: Some(Arc::new(Comp { takes })),
        automation: Vec::new(),
    })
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
        for note in take.notes.iter() {
            check::note(note, clip.len)?;
            if note.len > clip.len - note.start {
                return Err("a recorded note runs past the end of its take".into());
            }
        }
        check_midi(&take.midi, clip.len)?;
    }
    if last.notes != clip.notes || last.midi != clip.midi {
        return Err("clip content differs from its takes".into());
    }
    Ok(())
}
