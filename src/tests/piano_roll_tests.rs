use egui::{Rect, pos2};

use crate::model::{Cond, Note};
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
    use crate::ui::piano_roll::Drag;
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
            note: None,
        };
        let Some(Command::AddNotes { notes, .. }) = drag.edit(&clip, (to, 71)) else {
            panic!("expected a note")
        };
        assert_eq!((notes[0].start, notes[0].len, notes[0].pitch), (0, 700, 57));
    }
    let drag = Drag {
        from: (50, 125),
        note: Some(Note {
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
