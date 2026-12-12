//! Piano-roll gestures and the note edits they submit.
use crate::command::{Command, NoteSpec};
use crate::model::{Clip, ClipId, Cond, Note, PPQ, SIXTEENTH};

/// The grid choices in ticks. Off places, moves and sizes notes to the tick.
pub(crate) const GRIDS: [(&str, u32); 7] = [
    ("1/4", PPQ),
    ("1/8", PPQ / 2),
    ("1/8 triplet", PPQ / 3),
    ("1/16", SIXTEENTH),
    ("1/16 triplet", PPQ / 6),
    ("1/32", PPQ / 8),
    ("Off", 1),
];

/// What a drag does to the clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Gesture {
    /// From empty space: write a note.
    Draw,
    /// From a note: move that ID in one transaction.
    Move(Note),
    /// From a note's right edge: change its length.
    Resize(Note),
}

pub(crate) struct Drag {
    pub(crate) from: (u32, u8),
    pub(crate) gesture: Gesture,
    /// The snap in ticks; 1 is off the grid.
    pub(crate) grid: u32,
}

impl Drag {
    fn snap(&self, tick: u32) -> u32 {
        tick / self.grid * self.grid
    }

    /// Compute the same placement for the drag preview and its eventual command.
    fn placement(&self, clip_len: u32, to: (u32, u8)) -> (u32, u32, u8) {
        let a = self.snap(self.from.0);
        let b = self.snap(to.0);
        match self.gesture {
            Gesture::Move(note) => {
                let start = (i64::from(note.start) + i64::from(b) - i64::from(a))
                    .clamp(0, i64::from(clip_len - 1)) as u32;
                let pitch = (i32::from(note.pitch) + i32::from(to.1) - i32::from(self.from.1))
                    .clamp(0, 127) as u8;
                (start, note.len, pitch)
            }
            // The end covers the step under the pointer, and at least the step the note starts in.
            Gesture::Resize(note) => {
                let end = (b.max(self.snap(note.start)) + self.grid).min(clip_len);
                (note.start, end - note.start, note.pitch)
            }
            // Off the grid a drag spans exactly what it covered; a click writes a sixteenth.
            Gesture::Draw if self.grid == 1 => {
                let start = a.min(b);
                let len = if a == b { SIXTEENTH } else { a.max(b) - start };
                (start, len.min(clip_len - start), self.from.1)
            }
            Gesture::Draw => {
                let start = a.min(b);
                (
                    start,
                    (a.max(b) + self.grid).min(clip_len) - start,
                    self.from.1,
                )
            }
        }
    }

    pub(crate) fn edit(&self, clip: &Clip, to: (u32, u8)) -> Option<Command> {
        let (start, len, pitch) = self.placement(clip.len, to);
        match self.gesture {
            Gesture::Move(note) => {
                (start != note.start || pitch != note.pitch).then(|| Command::MoveNotes {
                    clip: clip.id,
                    ids: vec![note.id],
                    ticks: i64::from(start) - i64::from(note.start),
                    semitones: i32::from(pitch) - i32::from(note.pitch),
                })
            }
            Gesture::Resize(note) => (len != note.len).then(|| Command::EditNotes {
                clip: clip.id,
                ids: vec![note.id],
                len: Some(len),
                vel: None,
                prob: None,
                ratchet: None,
                cond: None,
            }),
            Gesture::Draw => Some(Command::AddNotes {
                clip: clip.id,
                notes: vec![NoteSpec {
                    start,
                    len,
                    pitch,
                    vel: None,
                    prob: None,
                    ratchet: None,
                    cond: None,
                }],
            }),
        }
    }
}

/// A control of the selected note.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Field {
    Len,
    Vel,
    Prob,
    Ratchet,
    Pass,
    Every,
}

/// The selected note's command for one control's new value.
pub(crate) fn note_edit(clip: ClipId, note: &Note, field: Field, value: f64) -> Command {
    let whole = value.round().clamp(0.0, f64::from(u32::MAX));
    let small = whole.min(255.0) as u8;
    let (mut len, mut vel, mut prob, mut ratchet, mut cond) = (None, None, None, None, None);
    match field {
        Field::Len => len = Some(whole as u32),
        Field::Vel => vel = Some(small),
        Field::Prob => prob = Some((value / 100.0).clamp(0.0, 1.0) as f32),
        Field::Ratchet => ratchet = Some(small),
        Field::Pass => {
            cond = Some(Cond {
                a: small,
                b: note.cond.b,
            })
        }
        // Fewer passes bring the chosen pass along.
        Field::Every => {
            cond = Some(Cond {
                a: note.cond.a.min(small),
                b: small,
            })
        }
    }
    Command::EditNotes {
        clip,
        ids: vec![note.id],
        len,
        vel,
        prob,
        ratchet,
        cond,
    }
}
