use egui::{Rect, pos2};

use crate::model::{Cond, Note, SIXTEENTH};
use crate::ui::piano_roll::Grid;

fn grid() -> Grid {
    Grid {
        rect: Rect::from_min_max(pos2(40.0, 20.0), pos2(200.0, 260.0)),
        first: 3840,
        end: 7680,
        lowest: 48,
    }
}

#[test]
fn pointer_and_painted_notes_share_the_same_time_and_pitch_axes() {
    let g = grid();
    assert_eq!(g.cell(pos2(40.0, 20.0)), Some((3840, 71)));
    assert_eq!(g.cell(pos2(120.0, 259.9)), Some((5760, 48)));
    for p in [pos2(39.9, 100.0), pos2(200.0, 100.0), pos2(100.0, 260.0)] {
        assert_eq!(g.cell(p), None);
    }
    let n = Note {
        id: 3,
        start: 4800,
        len: 480,
        pitch: 60,
        vel: 100,
        prob: 1.0,
        ratchet: 1,
        cond: Cond::ALWAYS,
    };
    let drawn = g.note_rect(n.start, n.len, n.pitch).unwrap();
    assert_eq!(drawn.left(), g.x(n.start));
    assert_eq!(g.cell(drawn.center()), Some((5040, 60)));
    assert_eq!(g.note_rect(n.start, n.len, 47), None);
    assert_eq!(g.note_rect(n.start, n.len, 72), None);
    assert_eq!(g.note_rect(0, n.len, n.pitch), None);
    assert_eq!(
        g.note_rect(3600, n.len, n.pitch).unwrap().left(),
        g.rect.left()
    );
    assert_eq!(
        g.note_rect(7640, n.len, n.pitch).unwrap().right(),
        g.rect.right()
    );
}

#[test]
fn drawing_in_either_direction_stops_at_the_clip_end_and_moving_preserves_an_off_grid_start() {
    use crate::command::Command;
    use crate::model::{Clip, ClipId};
    use crate::ui::piano_roll::{Drag, Gesture};
    use std::sync::Arc;
    let clip = Clip {
        id: ClipId(12),
        name: "Lead".into(),
        len: 700,
        notes: Arc::default(),
        next_note: 1,
        automation: Vec::new(),
    };
    for (from, to) in [(12, 680), (680, 12)] {
        let drag = Drag {
            from: (from, 57),
            gesture: Gesture::Draw,
            grid: SIXTEENTH,
        };
        let Some(Command::AddNotes { notes, .. }) = drag.edit(&clip, (to, 71)) else {
            panic!("expected a note")
        };
        assert_eq!((notes[0].start, notes[0].len, notes[0].pitch), (0, 700, 57));
    }
    let drag = Drag {
        from: (50, 125),
        grid: SIXTEENTH,
        gesture: Gesture::Move(Note {
            id: 8,
            start: 45,
            len: 220,
            pitch: 125,
            vel: 100,
            prob: 1.0,
            ratchet: 1,
            cond: Cond::ALWAYS,
        }),
    };
    assert_eq!(
        drag.edit(&clip, (250, 127)),
        Some(Command::MoveNotes {
            clip: clip.id,
            ids: vec![8],
            ticks: 240,
            semitones: 2
        })
    );
    assert_eq!(drag.edit(&clip, (55, 125)), None);
}

fn note(id: u32, start: u32, len: u32) -> Note {
    Note {
        id,
        start,
        len,
        pitch: 60,
        vel: 100,
        prob: 1.0,
        ratchet: 1,
        cond: Cond::ALWAYS,
    }
}

fn four_bars() -> crate::model::Clip {
    crate::model::Clip {
        id: crate::model::ClipId(1),
        name: "Keys".into(),
        len: 3840,
        notes: std::sync::Arc::default(),
        next_note: 1,
        automation: Vec::new(),
    }
}

#[test]
fn the_chosen_grid_snaps_drawing_and_off_the_grid_a_drag_spans_exactly_what_it_covered() {
    use crate::command::Command;
    use crate::model::PPQ;
    use crate::ui::piano_roll::{Drag, Gesture};
    let clip = four_bars();
    let draw = |grid, from, to| {
        let drag = Drag {
            from: (from, 60),
            gesture: Gesture::Draw,
            grid,
        };
        match drag.edit(&clip, (to, 60)) {
            Some(Command::AddNotes { notes, .. }) => (notes[0].start, notes[0].len),
            other => panic!("expected a note, got {other:?}"),
        }
    };
    assert_eq!(draw(PPQ / 3, 700, 1000), (640, 640));
    assert_eq!(draw(PPQ, 100, 100), (0, PPQ));
    assert_eq!(draw(1, 1003, 1517), (1003, 514));
    assert_eq!(draw(1, 1517, 1003), (1003, 514));
    assert_eq!(draw(1, 1003, 1003), (1003, SIXTEENTH));
    assert_eq!(draw(1, 3800, 3800), (3800, 40));
}

#[test]
fn dragging_a_right_edge_sets_the_length_on_the_grid_and_keeps_at_least_the_first_step() {
    use crate::command::Command;
    use crate::ui::piano_roll::{Drag, Gesture};
    let clip = four_bars();
    let resize = |grid, to| {
        Drag {
            from: (700, 60),
            gesture: Gesture::Resize(note(4, 250, 470)),
            grid,
        }
        .edit(&clip, (to, 64))
    };
    let len = |cmd| match cmd {
        Some(Command::EditNotes {
            ids,
            len,
            vel: None,
            prob: None,
            ratchet: None,
            cond: None,
            ..
        }) if ids == [4] => len,
        other => panic!("expected a length, got {other:?}"),
    };
    assert_eq!(len(resize(SIXTEENTH, 1000)), Some(950));
    assert_eq!(len(resize(SIXTEENTH, 10)), Some(230));
    assert_eq!(len(resize(SIXTEENTH, 3839)), Some(3590));
    assert_eq!(len(resize(1, 900)), Some(651));
    assert_eq!(resize(SIXTEENTH, 600), None);
}

#[test]
fn every_note_control_sends_a_value_the_clip_accepts() {
    use crate::command::{Author, Command, NoteSpec, Session, Transaction, apply_tx};
    use crate::model::TrackId;
    use crate::ui::piano_roll::{Field, note_edit};
    let run = |s: Session, cmds| {
        let tx = Transaction {
            author: Author::User,
            label: "test".into(),
            at: crate::command::At::Now,
            cmds,
        };
        apply_tx(s, &tx, 0).unwrap().session
    };
    let spec = NoteSpec {
        start: 0,
        len: 240,
        pitch: 60,
        vel: None,
        prob: None,
        ratchet: None,
        cond: Some(Cond { a: 3, b: 4 }),
    };
    let s = run(
        Session::default(),
        vec![
            Command::AddTrack {
                name: "Keys".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: None,
                notes: Some(vec![spec]),
                launch: None,
            },
        ],
    );
    let clip = s.project.tracks[0].clips[0].id;
    let edited = |field, value| {
        let n = s.project.tracks[0].clips[0].notes[0];
        let s = run(s.clone(), vec![note_edit(clip, &n, field, value)]);
        s.project.tracks[0].clips[0].notes[0]
    };
    assert_eq!(edited(Field::Len, 719.6).len, 720);
    assert_eq!(edited(Field::Vel, 64.0).vel, 64);
    assert_eq!(edited(Field::Prob, 25.0).prob, 0.25);
    assert_eq!(edited(Field::Ratchet, 4.0).ratchet, 4);
    assert_eq!(edited(Field::Pass, 1.0).cond, Cond { a: 1, b: 4 });
    // Fewer passes than the chosen one bring it along.
    assert_eq!(edited(Field::Every, 2.0).cond, Cond { a: 2, b: 2 });
    assert_eq!(edited(Field::Every, 16.0).cond, Cond { a: 3, b: 16 });
}
