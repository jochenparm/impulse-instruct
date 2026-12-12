// ─── tests/recording_tests.rs ────────────────────────────────────────────────
// Where the song is in time (the clock's anchor), and takes: notes played
// at known instants land on the ticks heard then.

use std::time::{Duration, Instant};

use crate::command::{MAX_CLIP_TICKS, NoteSpec};
use crate::conductor::{Anchor, ClockStatus};
use crate::midi::record::Take;
use crate::model::TrackId;

const BAR: u32 = 3_840;

/// Bars of 4/4 from tick 0.
fn four() -> crate::model::Meter<'static> {
    crate::model::Meter {
        num: 4,
        den: 4,
        changes: &[],
        start: 0,
        cycle: None,
    }
}

fn note(start: u32, len: u32, pitch: u8, vel: u8) -> NoteSpec {
    NoteSpec {
        start,
        len,
        pitch,
        vel: Some(vel),
        prob: None,
        ratchet: None,
        cond: None,
    }
}

#[test]
fn an_anchor_tells_the_tick_heard_before_and_after_it() {
    let at = Instant::now() + Duration::from_secs(1);
    let anchor = Anchor {
        at,
        tick: 3_840.0,
        rate: 1_920.0,
        end: None,
    };
    assert_eq!(anchor.tick_at(at), 3_840.0);
    assert_eq!(anchor.tick_at(at + Duration::from_millis(500)), 4_800.0);
    assert_eq!(anchor.tick_at(at - Duration::from_millis(250)), 3_360.0);
    let stopped = Anchor {
        rate: 0.0,
        ..anchor
    };
    assert_eq!(stopped.tick_at(at + Duration::from_secs(9)), 3_840.0);
}

#[test]
fn the_clock_publishes_its_anchor_whole() {
    let clock = ClockStatus::default();
    assert_eq!(clock.anchor(), None, "before the first block");
    let anchor = Anchor {
        at: Instant::now() + Duration::from_millis(20),
        tick: 1_234.5,
        rate: 1_920.0,
        end: None,
    };
    clock.set_anchor(anchor);
    let read = clock.anchor().unwrap();
    assert_eq!((read.tick, read.rate), (1_234.5, 1_920.0));
    let off = read.at.max(anchor.at) - read.at.min(anchor.at);
    assert!(off < Duration::from_micros(1), "{off:?}");
}

#[test]
fn recorded_ticks_match_the_instants_notes_were_played() {
    // 120 BPM: 1920 ticks a second; the second bar is heard from `t0`.
    let t0 = Instant::now();
    let anchor = Anchor {
        at: t0,
        tick: f64::from(BAR),
        rate: 1_920.0,
        end: None,
    };
    let at = |ms: u64| anchor.tick_at(t0 + Duration::from_millis(ms));
    let mut take = Take::new(TrackId(2));
    take.note_on(at(125), 60, 100);
    take.note_off(at(375), 60);
    take.note_on(at(500), 64, 80);
    take.note_on(at(625), 67, 90);
    take.note_off(at(750), 64);
    let (bars, notes) = take.finish(at(1_000), four()).unwrap();
    // The clip starts on the second bar; the held key ends at the stop.
    assert_eq!(bars, 1);
    assert_eq!(
        notes,
        [
            note(240, 480, 60, 100),
            note(960, 480, 64, 80),
            note(1_200, 720, 67, 90)
        ]
    );
}

#[test]
fn a_take_rounds_to_ticks_restarts_a_repeated_key_and_counts_whole_bars() {
    let mut take = Take::new(TrackId(0));
    take.note_on(3_839.6, 48, 0);
    take.note_on(4_000.2, 48, 127);
    take.note_off(4_000.4, 48);
    take.note_on(7_700.0, 50, 64);
    take.note_off(7_900.0, 50);
    let (bars, notes) = take.finish(8_000.0, four()).unwrap();
    // The first key went down just before the second bar: the clip starts
    // on the first, and the next press of the same key ended it.
    assert_eq!(bars, 3);
    assert_eq!(
        notes,
        [
            note(3_840, 160, 48, 1),
            note(4_000, 1, 48, 127),
            note(7_700, 200, 50, 64)
        ]
    );
    assert_eq!(
        Take::new(TrackId(0)).finish(10.0, four()),
        None,
        "no notes, no clip"
    );

    let mut long = Take::new(TrackId(0));
    long.note_on(0.0, 60, 100);
    long.note_off(10.0, 60);
    long.note_on(f64::from(MAX_CLIP_TICKS) + 10.0, 62, 100);
    long.note_off(f64::from(MAX_CLIP_TICKS) + 20.0, 62);
    // The note past the longest clip is left out; the clip fits the rest.
    let (bars, notes) = long.finish(0.0, four()).unwrap();
    assert_eq!((bars, notes), (1, vec![note(0, 10, 60, 100)]));
}
