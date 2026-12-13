// ─── tests/render_tests.rs ───────────────────────────────────────────────────
// Golden event lists for the block renderer.  At 120 BPM and 48 kHz one tick
// is 25 samples, so every expected sample position below is 25 × its tick.
// Each case renders with several block sizes: the result must not depend on
// where blocks happen to start.

use std::sync::Arc;

use crate::model::{ClipId, Cond, Note, Tempo, TrackId};
use crate::sequencer::prob_hit;
use crate::sequencer::render::{
    EventKind, Events, PlaybackSnapshot, RenderState, TrackPlay, render_block, swing_tick,
};

const RATE: f64 = 48_000.0;
const BAR: u32 = 3840;
/// Samples per tick at 120 BPM and 48 kHz.
const SPT: u64 = 25;

fn n(id: u32, start: u32, len: u32, pitch: u8) -> Note {
    Note {
        id,
        start,
        len,
        pitch,
        vel: 100,
        prob: 1.0,
        ratchet: 1,
        cond: Cond::ALWAYS,
    }
}

fn snap(bpm: f64, swing: f32, len: u32, notes: Vec<Note>) -> PlaybackSnapshot {
    PlaybackSnapshot {
        audition: None,
        epoch: 0,
        song: None,
        rev: 0,
        tempo: Tempo {
            bpm,
            swing,
            ..Tempo::default()
        },
        muted: Default::default(),
        modulators: Vec::new(),
        tracks: vec![TrackPlay {
            track: TrackId(0),
            clip: ClipId(1),
            len,
            launch: 0,
            duration: None,
            offset: 0,
            audio: None,
            notes: Arc::new(notes),
            automation: Arc::default(),
            midi: Arc::default(),
        }],
        switch_at: None,
        tempo_changes: Arc::default(),
        meter_changes: Arc::default(),
    }
}

/// An event at an absolute sample: (sample, on?, pitch).
type At = (u64, bool, u8);

/// Play `cur` from tick 0 for `samples` samples in blocks of `block`; at
/// sample `swap.0` (block-aligned or not) hand `swap.1` over as the next
/// snapshot.  Returns events with absolute samples, and where the switch
/// happened.
fn play(
    cur: PlaybackSnapshot,
    swap: Option<(u64, PlaybackSnapshot)>,
    block: u32,
    samples: u64,
) -> (Vec<At>, Option<u64>) {
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(256);
    let (mut cur, mut pending, mut next) = (cur, swap, None);
    let (mut events, mut switched) = (Vec::new(), None);
    let mut at = 0u64;
    while at < samples {
        if let Some((when, _)) = &pending
            && at >= *when
        {
            next = pending.take().map(|(_, s)| s);
        }
        let frames = block.min((samples - at) as u32);
        let done = render_block(&cur, next.as_ref(), &mut state, frames, RATE, &mut out);
        assert_eq!(out.dropped, 0);
        for e in out.as_slice() {
            let (on, pitch) = match e.kind {
                EventKind::NoteOn { pitch, .. } => (true, pitch),
                EventKind::NoteOff { pitch } => (false, pitch),
                other => {
                    panic!("unexpected event {other:?}")
                }
            };
            events.push((at + u64::from(e.frame), on, pitch));
        }
        if let Some(frame) = done {
            cur = next.take().unwrap();
            switched = Some(at + u64::from(frame));
        }
        at += u64::from(frames);
    }
    (events, switched)
}

/// The same events for every block size.  (An immediate switch happens at
/// the first block start after the hand-over, so where it happens does
/// depend on the block size; a bar-line switch does not.)
fn golden_events(
    cur: PlaybackSnapshot,
    swap: Option<(u64, PlaybackSnapshot)>,
    samples: u64,
) -> Vec<At> {
    let first = play(cur.clone(), swap.clone(), 64, samples).0;
    for block in [77, 128, 1000] {
        assert_eq!(
            play(cur.clone(), swap.clone(), block, samples).0,
            first,
            "block size {block}"
        );
    }
    first
}

/// The same events and switch sample for every block size.
fn golden(
    cur: PlaybackSnapshot,
    swap: Option<(u64, PlaybackSnapshot)>,
    samples: u64,
) -> (Vec<At>, Option<u64>) {
    let first = play(cur.clone(), swap.clone(), 64, samples);
    for block in [77, 128, 1000] {
        assert_eq!(
            play(cur.clone(), swap.clone(), block, samples),
            first,
            "block size {block}"
        );
    }
    first
}

fn on(tick: u64, pitch: u8) -> At {
    (tick * SPT, true, pitch)
}

fn off(tick: u64, pitch: u8) -> At {
    (tick * SPT, false, pitch)
}

#[test]
fn a_note_starts_and_ends_on_its_samples() {
    let (events, _) = golden(
        snap(120.0, 0.0, BAR, vec![n(1, 240, 240, 60)]),
        None,
        30_000,
    );
    assert_eq!(events, [on(240, 60), off(480, 60)]);
}

#[test]
fn the_loop_wraps_and_the_note_off_comes_before_the_next_note_on() {
    let notes = vec![n(1, 0, 240, 36), n(2, 3600, 240, 38)];
    let (events, _) = golden(snap(120.0, 0.0, BAR, notes), None, u64::from(2 * BAR) * SPT);
    assert_eq!(
        events,
        [
            on(0, 36),
            off(240, 36),
            on(3600, 38),
            off(3840, 38),
            on(3840, 36),
            off(4080, 36),
            on(7440, 38),
        ]
    );
}

#[test]
fn a_tempo_change_on_the_bar_line_applies_from_its_sample() {
    // One note per quarter; after the first bar the tempo halves, so a
    // quarter takes 48000 samples instead of 24000.
    let quarters = |len| {
        (0..4)
            .map(|q| n(q + 1, q * 960, len, 60))
            .collect::<Vec<_>>()
    };
    let fast = snap(120.0, 0.0, BAR, quarters(120));
    let mut slow = snap(60.0, 0.0, BAR, quarters(120));
    slow.switch_at = Some(u64::from(BAR));
    // Handed over well before the bar line; it waits for it.
    let (events, switched) = golden(fast, Some((50_000, slow)), 200_000);
    assert_eq!(switched, Some(96_000));
    let ons: Vec<u64> = events.iter().filter(|e| e.1).map(|e| e.0).collect();
    assert_eq!(ons, [0, 24_000, 48_000, 72_000, 96_000, 144_000, 192_000]);
    // The last fast note still ends on time; the first slow one lasts twice
    // as many samples.
    assert!(events.contains(&(72_000 + 3_000, false, 60)));
    assert!(events.contains(&(96_000 + 6_000, false, 60)));
}

#[test]
fn swing_delays_the_off_beat_sixteenth() {
    assert_eq!(swing_tick(240.0, 0.0), 240.0);
    assert_eq!(swing_tick(240.0, 0.5), 300.0);
    assert_eq!(swing_tick(240.0, 1.0), 360.0);
    assert_eq!(swing_tick(480.0, 1.0), 480.0, "the pair keeps its length");
    let notes = vec![n(1, 0, 60, 42), n(2, 240, 60, 42)];
    let (events, _) = golden(snap(120.0, 1.0, BAR, notes), None, 20_000);
    assert_eq!(events, [on(0, 42), off(60, 42), on(360, 42), off(420, 42)]);
}

#[test]
fn a_ratchet_repeats_the_note_evenly_at_half_its_slot() {
    let mut note = n(1, 0, 960, 38);
    note.ratchet = 4;
    let (events, _) = golden(snap(120.0, 0.0, BAR, vec![note]), None, 25_000);
    assert_eq!(
        events,
        [
            on(0, 38),
            off(120, 38),
            on(240, 38),
            off(360, 38),
            on(480, 38),
            off(600, 38),
            on(720, 38),
            off(840, 38),
        ]
    );
}

#[test]
fn a_short_ratchet_keeps_its_gaps_when_its_repeats_share_a_block() {
    let mut note = n(1, 0, 32, 38);
    note.ratchet = 2;
    let (events, _) = golden(snap(120.0, 0.0, BAR, vec![note]), None, 5_000);
    assert_eq!(events, [on(0, 38), off(8, 38), on(16, 38), off(24, 38)]);
}

#[test]
fn a_condition_plays_on_its_passes_only() {
    let mut note = n(1, 0, 240, 36);
    note.cond = Cond { a: 2, b: 4 };
    let len = 960;
    let (events, _) = golden(
        snap(120.0, 0.0, len, vec![note]),
        None,
        9 * u64::from(len) * SPT,
    );
    let ons: Vec<u64> = events.iter().filter(|e| e.1).map(|e| e.0 / SPT).collect();
    // Passes 1 and 5 (counted from 0): the 2nd of every 4.
    assert_eq!(ons, [960, 5 * 960]);
}

#[test]
fn probability_is_the_same_on_every_run_and_follows_prob_hit() {
    let mut note = n(7, 0, 120, 60);
    note.prob = 0.5;
    let len = 480;
    let passes = 32;
    let (events, _) = golden(
        snap(120.0, 0.0, len, vec![note]),
        None,
        passes * u64::from(len) * SPT,
    );
    let played: Vec<u64> = events
        .iter()
        .filter(|e| e.1)
        .map(|e| e.0 / SPT / u64::from(len))
        .collect();
    let expected: Vec<u64> = (0..passes)
        .filter(|&pass| prob_hit(0.5, 7, pass as u32, 0))
        .collect();
    assert_eq!(played, expected);
    assert!(
        (8..=24).contains(&played.len()),
        "{} of {passes}",
        played.len()
    );
}

#[test]
fn a_sounding_note_still_ends_after_its_clip_is_edited_away() {
    let long = snap(120.0, 0.0, BAR, vec![n(1, 0, 3000, 48)]);
    let empty = snap(120.0, 0.0, BAR, vec![]);
    let events = golden_events(long, Some((1_000, empty)), 100_000);
    assert_eq!(events, [on(0, 48), off(3000, 48)]);
    // The same when the track disappears altogether.
    let long = snap(120.0, 0.0, BAR, vec![n(1, 0, 3000, 48)]);
    let mut gone = snap(120.0, 0.0, BAR, vec![]);
    gone.tracks.clear();
    let events = golden_events(long, Some((1_000, gone)), 100_000);
    assert_eq!(events, [on(0, 48), off(3000, 48)]);
}

#[test]
fn an_overlapping_note_of_the_same_pitch_retriggers() {
    let notes = vec![n(1, 0, 960, 60), n(2, 480, 240, 60)];
    let (events, _) = golden(snap(120.0, 0.0, BAR, notes), None, 30_000);
    assert_eq!(events, [on(0, 60), off(480, 60), on(480, 60), off(720, 60)]);
}

/// At 120 BPM and 1920 Hz each sample is one tick. Keep the velocities to
/// distinguish rolls that retrigger the same pitch.
fn roll_events(cur: &PlaybackSnapshot, block: u32, stop: u32) -> Vec<(u32, EventKind)> {
    let mut state = RenderState::default();
    state.play_from(0.0);
    state.end_at(Some(f64::from(stop)));
    let mut out = Events::with_capacity(64);
    let mut events = Vec::new();
    for at in (0..stop + 2 * block).step_by(block as usize) {
        render_block(cur, None, &mut state, block, 1920.0, &mut out);
        assert_eq!(out.dropped, 0);
        events.extend(out.as_slice().iter().map(|e| (at + e.frame, e.kind)));
    }
    assert_eq!(state.sounding(), 0);
    events
}

#[test]
fn interleaved_rolls_retrigger_the_same_pitch_in_time_order() {
    let mut first = n(1, 3330, 720, 41);
    first.ratchet = 4;
    let mut second = n(2, 3660, 810, 41);
    second.ratchet = 3;
    second.vel = 80;
    let mut cur = snap(120.0, 0.0, 2 * BAR, vec![first, second]);
    cur.tracks[0].launch = 990;
    cur.tracks[0].offset = 3450;

    // At tick 1200 the second roll starts between two repeats of the first.
    let on = |vel| EventKind::NoteOn { pitch: 41, vel };
    let off = EventKind::NoteOff { pitch: 41 };
    let expected = [
        (1050, on(100)),
        (1140, off),
        (1200, on(80)),
        (1230, off),
        (1230, on(100)),
        (1320, off),
        (1410, on(100)),
        (1470, off),
        (1470, on(80)),
        (1605, off),
        (1740, on(80)),
        (1800, off), // Stop during the final repeat.
    ];
    for block in [1, 256] {
        assert_eq!(
            roll_events(&cur, block, 1800),
            expected,
            "block size {block}"
        );
    }
}

#[test]
fn rolls_starting_on_the_same_pitch_and_sample_sound_one_attack() {
    let mut first = n(1, 0, 32, 41);
    first.ratchet = 2;
    let mut second = n(2, 16, 28, 41);
    second.ratchet = 2;
    second.vel = 80;
    let cur = snap(120.0, 0.0, BAR, vec![first, second, n(3, 16, 32, 55)]);

    // At 16 the first roll repeats just as the second begins. The later
    // roll supplies both velocity 80 and the seven-tick gate.
    let on = |pitch, vel| EventKind::NoteOn { pitch, vel };
    let off = |pitch| EventKind::NoteOff { pitch };
    let expected = [
        (0, on(41, 100)),
        (8, off(41)),
        (16, on(41, 80)),
        (16, on(55, 100)),
        (23, off(41)),
        (30, on(41, 80)),
        (37, off(41)),
        (48, off(55)),
    ];
    for block in [1, 256] {
        assert_eq!(roll_events(&cur, block, 50), expected, "block size {block}");
    }
}

#[test]
fn a_full_event_buffer_keeps_the_release_for_the_roll_it_started() {
    let mut first = n(1, 0, 32, 41);
    first.ratchet = 2;
    let mut second = n(2, 4, 28, 41);
    second.ratchet = 2;
    let cur = snap(120.0, 0.0, BAR, vec![first, second]);
    let mut state = RenderState::default();
    state.play_from(0.0);
    state.end_at(Some(31.0));
    let mut out = Events::with_capacity(1);

    render_block(&cur, None, &mut state, 32, 1920.0, &mut out);
    assert_eq!(
        out.as_slice()[0].kind,
        EventKind::NoteOn {
            pitch: 41,
            vel: 100
        }
    );
    assert!(out.dropped > 0);
    assert!(!state.playing);

    render_block(&cur, None, &mut state, 32, 1920.0, &mut out);
    assert_eq!(out.as_slice().len(), 1);
    assert_eq!(out.as_slice()[0].kind, EventKind::NoteOff { pitch: 41 });
    assert_eq!(out.as_slice()[0].frame, 0);
    assert_eq!(state.sounding(), 0);
}

#[test]
fn stopping_ends_every_sounding_note_at_once() {
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(64);
    let cur = snap(120.0, 0.0, BAR, vec![n(1, 0, 3000, 60), n(2, 0, 3000, 64)]);
    render_block(&cur, None, &mut state, 128, RATE, &mut out);
    assert_eq!(state.sounding(), 2);
    state.stop();
    render_block(&cur, None, &mut state, 128, RATE, &mut out);
    let offs: Vec<(u32, EventKind)> = out.as_slice().iter().map(|e| (e.frame, e.kind)).collect();
    assert_eq!(offs.len(), 2);
    assert!(
        offs.iter()
            .all(|(frame, kind)| *frame == 0 && matches!(kind, EventKind::NoteOff { .. }))
    );
    assert_eq!(state.sounding(), 0);
}

#[test]
fn the_song_ends_on_its_end_tick_whatever_the_block_size() {
    use crate::model::modulation::{ModTarget, Modulation, Modulator, Shape};

    // A note held over the end, one on it and one after it.
    let notes = vec![n(1, 0, 3000, 60), n(2, 960, 240, 62), n(3, 1200, 240, 64)];
    let mut cur = snap(120.0, 0.0, BAR, notes);
    cur.modulators.push(Modulation {
        track: TrackId(0),
        target: ModTarget::Param {
            insert: None,
            id: 7,
        },
        modulator: Modulator {
            shape: Shape::Sine,
            period_ticks: 960,
            min: 0.0,
            max: 1.0,
            ..Modulator::default()
        },
    });
    for block in [64, 77, 128, 1000] {
        let mut state = RenderState::default();
        state.play_from(0.0);
        state.end_at(Some(960.0));
        let mut out = Events::with_capacity(64);
        let mut events = Vec::new();
        let mut releases = Vec::new();
        for at in (0..40_000).step_by(block as usize) {
            render_block(&cur, None, &mut state, block, RATE, &mut out);
            for e in out.as_slice() {
                let sample = at + u64::from(e.frame);
                let (on, pitch) = match e.kind {
                    EventKind::NoteOn { pitch, .. } => (true, pitch),
                    EventKind::NoteOff { pitch } => (false, pitch),
                    EventKind::ModParam { value, .. } => {
                        if value.is_none() {
                            releases.push(sample);
                        } else {
                            assert!(sample < 960 * SPT);
                        }
                        continue;
                    }
                    other => {
                        panic!("unexpected event {other:?}")
                    }
                };
                events.push((sample, on, pitch));
            }
        }
        assert_eq!(events, [on(0, 60), off(960, 60)], "block size {block}");
        assert_eq!(releases, [960 * SPT], "block size {block}");
        assert!(!state.playing);
        assert_eq!((state.sample(), state.tick()), (960 * SPT, 960.0));
    }
}

#[test]
fn a_clip_launched_on_a_later_bar_starts_its_first_pass_there() {
    let mut cur = snap(120.0, 0.0, BAR, vec![n(1, 0, 240, 36)]);
    cur.tracks[0].launch = u64::from(BAR);
    let (events, _) = golden(cur, None, u64::from(2 * BAR) * SPT);
    assert_eq!(events, [on(3840, 36), off(4080, 36)]);
}

#[test]
fn mute_cuts_a_held_midi_note_at_the_switch_sample() {
    let a = snap(120.0, 0.0, BAR, vec![n(1, 0, crate::model::PPQ, 60)]);
    let mut b = a.clone();
    b.tracks.clear();
    b.muted.insert(TrackId(0));
    b.switch_at = Some(10);
    let (events, switched) = play(a, Some((128, b)), 128, 512);
    assert_eq!(switched, Some(250));
    assert_eq!(events, vec![(0, true, 60), (250, false, 60)]);
}

#[test]
fn bar_mute_releases_the_final_ratchet_on_the_first_frame_of_the_new_snapshot() {
    let mut fast = n(1, BAR - 1, 1, 41);
    fast.ratchet = 8;
    let mut slow = n(2, BAR - 1, 1, 41);
    slow.ratchet = 4;
    slow.vel = 80;
    let before = snap(388.0, 0.0, BAR, vec![fast, slow]);
    let mut after = snap(388.0, 0.0, BAR, vec![n(3, 0, 1, 55)]);
    after.muted.insert(TrackId(0));
    after.switch_at = Some(u64::from(BAR));
    after.tracks[0].track = TrackId(1);
    after.tracks[0].launch = u64::from(BAR);

    let run = |block| {
        let mut state = RenderState::default();
        state.play_from(f64::from(BAR - 9));
        let mut out = Events::with_capacity(256);
        let mut events = Vec::new();
        let mut switched = None;
        for start in (0..256).step_by(block as usize) {
            let (current, next) = if switched.is_none() {
                (&before, Some(&after))
            } else {
                (&after, None)
            };
            if let Some(frame) = render_block(current, next, &mut state, block, 44_100.0, &mut out)
            {
                switched = Some(start + frame);
            }
            assert_eq!(out.dropped, 0);
            events.extend(out.as_slice().iter().map(|e| (start + e.frame, e.kind)));
        }
        assert_eq!(switched, Some(64));
        assert_eq!(state.sounding(), 0);
        events
    };
    let events = run(256);
    assert_eq!(run(64), events);
    let attack = EventKind::NoteOn {
        pitch: 55,
        vel: 100,
    };
    assert_eq!(
        events
            .iter()
            .filter(|(at, _)| *at == 64)
            .copied()
            .collect::<Vec<_>>(),
        [(64, EventKind::NoteOff { pitch: 41 }), (64, attack)]
    );
}

/// A one-lane automation of insert 5's parameter 1 in a 960-tick clip.
fn automated(bpm: f64, points: &[(u32, f64)]) -> PlaybackSnapshot {
    use crate::model::{AutoPoint, Automation, InsertId, ParamTarget};
    let mut s = snap(bpm, 0.0, 960, Vec::new());
    s.tracks[0].automation = Arc::new(vec![Automation {
        target: ParamTarget {
            insert: Some(InsertId(5)),
            id: 1,
        },
        points: points
            .iter()
            .map(|&(tick, value)| AutoPoint { tick, value })
            .collect(),
    }]);
    s
}

/// The parameter events of `samples` samples in blocks of `block`:
/// (sample, value).
fn param_events(cur: &PlaybackSnapshot, block: u32, samples: u64) -> Vec<(u64, f64)> {
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(256);
    let mut events = Vec::new();
    for start in (0..samples).step_by(block as usize) {
        render_block(cur, None, &mut state, block, RATE, &mut out);
        for e in out.as_slice() {
            let EventKind::Param { insert, id, value } = e.kind else {
                panic!("only automation here: {e:?}");
            };
            let five = Some(crate::model::InsertId(5));
            assert_eq!((e.track, insert, id), (TrackId(0), five, 1));
            events.push((start + u64::from(e.frame), value));
        }
    }
    events
}

#[test]
fn automation_sets_its_value_where_each_block_starts_and_on_each_point() {
    let cur = automated(120.0, &[(2, 0.5), (500, 1.0)]);
    let lane = cur.tracks[0].automation[0].clone();
    // Two passes of the clip, in blocks of 4 ticks and of 3.08 ticks.
    for block in [100u32, 77] {
        let events = param_events(&cur, block, 2 * 960 * SPT);
        let mut expected: Vec<(u64, f64)> = (0..2 * 960 * SPT)
            .step_by(block as usize)
            .map(|b| (b, lane.value_at(b as f64 / SPT as f64 % 960.0).unwrap()))
            .collect();
        for pass in [0, 960] {
            for (tick, value) in [(2, 0.5), (500, 1.0)] {
                let at = (pass + tick) * SPT;
                if !at.is_multiple_of(u64::from(block)) {
                    expected.push((at, value));
                }
            }
        }
        expected.sort_by_key(|e| e.0);
        let same = |(a, x): &(u64, f64), (b, y): &(u64, f64)| a == b && (x - y).abs() < 1e-9;
        assert!(
            events.len() == expected.len() && events.iter().zip(&expected).all(|(e, x)| same(e, x)),
            "block size {block}: {events:?} against {expected:?}"
        );
    }
}

#[test]
fn a_point_on_the_frame_a_block_starts_leaves_one_value_there() {
    // At 123 BPM a tick is 24.39 samples: the block from sample 1024
    // starts at tick 41.984, and the point at tick 42 falls on that frame.
    let cur = automated(123.0, &[(0, 0.0), (42, 1.0)]);
    let events = param_events(&cur, 64, 1088);
    let at_1024: Vec<f64> = events
        .iter()
        .filter(|(at, _)| *at == 1024)
        .map(|(_, v)| *v)
        .collect();
    assert_eq!(at_1024, [1.0]);
}

#[path = "p23_render_tests.rs"]
mod modulation;

#[test]
fn a_deferred_roll_release_keeps_the_last_live_key_up_in_a_full_block() {
    use crate::clock::EVENTS;
    use crate::sequencer::render::{OutEvent, render_with_live};

    let cur = snap(120.0, 0.0, BAR, vec![n(0, 0, 2, 41)]);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(EVENTS);
    // Track 0 plays the roll. Fill the remaining tracks with held live keys.
    let key = |i: usize, down| {
        let pitch = (i % 128) as u8;
        let kind = if down {
            EventKind::NoteOn { pitch, vel: 100 }
        } else {
            EventKind::NoteOff { pitch }
        };
        (
            cur.epoch,
            OutEvent {
                track: TrackId(1 + (i / 128) as u32),
                frame: 0,
                kind,
            },
        )
    };
    render_with_live(
        &cur,
        None,
        &mut state,
        128,
        RATE,
        &mut out,
        (0..EVENTS).map(|i| key(i, true)),
    );
    assert_eq!(out.as_slice().len(), EVENTS);
    assert!(out.as_slice().contains(&key(EVENTS - 1, true).1));

    // All but one live key lift. Starting the clip note fills the last slot,
    // leaving its release to share the following block with more live input.
    state.play_from(0.0);
    state.end_at(Some(4.0));
    render_with_live(
        &cur,
        None,
        &mut state,
        128,
        RATE,
        &mut out,
        (0..EVENTS - 1).map(|i| key(i, false)),
    );
    assert!(!state.playing);
    assert!(out.as_slice().iter().any(|e| e.track == TrackId(0) && matches!(e.kind, EventKind::NoteOn { pitch: 41, .. })));

    let last_key_up = key(EVENTS - 1, false);
    let live = (0..EVENTS - 1).map(|i| key(i, true)).chain([last_key_up]);
    render_with_live(&cur, None, &mut state, 128, RATE, &mut out, live);
    let roll_up = OutEvent {
        frame: 0,
        track: TrackId(0),
        kind: EventKind::NoteOff { pitch: 41 },
    };
    let mut releases = Vec::from(out.as_slice());
    for _ in 0..3 {
        render_block(&cur, None, &mut state, 128, RATE, &mut out);
        releases.extend_from_slice(out.as_slice());
    }
    for expected in [last_key_up.1, roll_up] {
        assert_eq!(
            releases
                .iter()
                .filter(|e| e.track == expected.track && e.kind == expected.kind)
                .count(),
            1,
            "{expected:?}"
        );
    }
}

#[test]
fn a_deferred_roll_release_leaves_a_reused_track_and_pitch_held_after_open() {
    use crate::clock::{EVENTS, send_midi};
    use crate::sequencer::render::{OutEvent, render_with_live};

    let mut before = snap(120.0, 0.0, BAR, vec![n(1, 0, 48, 41)]);
    before.epoch = 7;
    let mut after = snap(120.0, 0.0, BAR, vec![]);
    after.epoch = 8;
    let press = OutEvent {
        frame: 0,
        track: TrackId(0),
        kind: EventKind::NoteOn { pitch: 41, vel: 90 },
    };
    let lift = OutEvent {
        kind: EventKind::NoteOff { pitch: 41 },
        ..press
    };
    let other_lift = OutEvent {
        track: TrackId(1),
        kind: EventKind::NoteOff { pitch: 60 },
        ..press
    };
    for (plan, expected) in [(before.epoch, lift), (after.epoch, press)] {
        let mut state = RenderState::default();
        let mut out = Events::with_capacity(EVENTS);
        state.play_from(0.0);
        render_block(&before, None, &mut state, 8, 1920.0, &mut out);
        assert_eq!(
            out.as_slice(),
            &[OutEvent {
                kind: EventKind::NoteOn {
                    pitch: 41,
                    vel: 100
                },
                ..press
            }]
        );

        state.stop();
        let live = std::iter::repeat_n((after.epoch, other_lift), EVENTS - 1)
            .chain([(after.epoch, press)]);
        let switched =
            render_with_live(&before, Some(&after), &mut state, 8, 1920.0, &mut out, live);
        assert_eq!(switched, Some(0));
        let change = switched.map(|at| (at, after.epoch));
        let (mut midi, mut receiver) = rtrb::RingBuffer::new(EVENTS + 1);
        send_midi(
            &mut midi,
            &out,
            std::time::Instant::now(),
            1920.0,
            before.epoch,
            change,
        );
        let received: Vec<_> = std::iter::from_fn(|| receiver.pop().ok())
            .filter(|e| e.track == press.track)
            .map(|e| (e.epoch, e.kind))
            .collect();
        assert_eq!(
            received,
            [(before.epoch, lift.kind), (after.epoch, press.kind)]
        );

        let track_events: Vec<_> = out
            .for_mix_plan(plan, before.epoch, change)
            .iter()
            .filter(|e| e.track == press.track)
            .copied()
            .collect();
        assert_eq!(track_events, [expected]);

        for _ in 0..3 {
            render_block(&after, None, &mut state, 8, 1920.0, &mut out);
            assert!(
                !out.for_mix_plan(after.epoch, after.epoch, None)
                    .iter()
                    .any(|e| e.track == lift.track && e.kind == lift.kind)
            );
        }
        render_with_live(
            &after,
            None,
            &mut state,
            8,
            1920.0,
            &mut out,
            std::iter::once((after.epoch, lift)),
        );
        assert_eq!(out.for_mix_plan(after.epoch, after.epoch, None), &[lift]);
    }
}

#[test]
fn a_full_outgoing_plugin_plan_keeps_its_release_within_block_capacity() {
    use crate::clock::EVENTS;
    use crate::sequencer::render::{OutEvent, render_with_live};

    let mut before = snap(120.0, 0.0, BAR, vec![n(1, 0, 48, 41)]);
    before.epoch = 7;
    let mut after = snap(120.0, 0.0, BAR, vec![]);
    after.epoch = 8;
    after.switch_at = Some(12);
    let incoming = OutEvent {
        frame: 0,
        track: TrackId(0),
        kind: EventKind::NoteOn {
            pitch: 60,
            vel: 100,
        },
    };
    let lift = EventKind::NoteOff { pitch: 41 };

    for (switch_plan, following_plan) in [(7, 7), (7, 8), (8, 8)] {
        let mut state = RenderState::default();
        let mut out = Events::with_capacity(EVENTS);
        state.play_from(0.0);
        // At one tick per sample, the old note is still held at the switch four frames into the next block.
        render_block(&before, None, &mut state, 8, 1920.0, &mut out);
        assert!(matches!(
            out.as_slice(),
            [OutEvent {
                kind: EventKind::NoteOn { pitch: 41, .. },
                ..
            }]
        ));

        let live = std::iter::repeat_n((before.epoch, incoming), EVENTS);
        let switched =
            render_with_live(&before, Some(&after), &mut state, 8, 1920.0, &mut out, live);
        assert_eq!(switched, Some(4));
        let delivered = out.for_mix_plan(switch_plan, before.epoch, Some((4, after.epoch)));
        assert!(delivered.len() <= EVENTS);
        let first = delivered
            .iter()
            .filter(|e| e.track == incoming.track && e.kind == lift)
            .count();
        if switch_plan == before.epoch {
            assert!(delivered.contains(&incoming));
        } else {
            assert!(delivered.is_empty());
        }

        render_block(&after, None, &mut state, 8, 1920.0, &mut out);
        let delivered = out.for_mix_plan(following_plan, after.epoch, None);
        let second = delivered
            .iter()
            .filter(|e| e.track == incoming.track && e.kind == lift)
            .count();
        assert!(delivered.len() <= EVENTS);
        if following_plan == before.epoch {
            assert_eq!(first + second, 1, "the outgoing plan keeps its release");
        } else {
            assert_eq!(
                second, 0,
                "the replacement cannot inherit a deferred release"
            );
        }
    }
}

#[test]
fn an_outgoing_plan_releases_live_and_sequenced_notes_before_automation() {
    use crate::sequencer::render::{OutEvent, render_with_live};

    let mut before = snap(120.0, 0.0, BAR, vec![n(0, 0, 48, 41)]);
    before.epoch = 7;
    let mut after = automated(120.0, &[(0, 0.0), (1, 0.5), (3, 1.0)]);
    after.epoch = 8;
    after.tracks[0].launch = 8;
    let key = |kind| OutEvent {
        frame: 0,
        track: TrackId(0),
        kind,
    };
    let press = key(EventKind::NoteOn { pitch: 67, vel: 90 });
    let live_up = key(EventKind::NoteOff { pitch: 67 });
    let clip_down = key(EventKind::NoteOn {
        pitch: 41,
        vel: 100,
    });
    let clip_up = key(EventKind::NoteOff { pitch: 41 });
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(3);
    out.set_mix_plan(before.epoch);
    render_with_live(
        &before,
        None,
        &mut state,
        8,
        1920.0,
        &mut out,
        [(before.epoch, press)].into_iter(),
    );
    assert_eq!(
        out.for_mix_plan(before.epoch, before.epoch, None),
        &[clip_down, press]
    );

    // At one tick per frame the new clip fills all three slots with automation.
    // The old instrument still owns the live key and the retiring clip note.
    let switched = render_with_live(
        &before,
        Some(&after),
        &mut state,
        8,
        1920.0,
        &mut out,
        [(before.epoch, live_up)].into_iter(),
    );
    assert_eq!(switched, Some(0));
    let change = switched.map(|at| (at, after.epoch));
    let params = out.as_slice().to_vec();
    assert_eq!(params.len(), 3);
    assert!(
        params
            .iter()
            .all(|e| matches!(e.kind, EventKind::Param { .. }))
    );
    assert_eq!(out.dropped, 0);
    let delivered = out.for_mix_plan(before.epoch, before.epoch, change);
    assert_eq!(delivered, &[clip_up, live_up, params[0]]);
    assert_eq!(out.dropped, 2);

    render_block(&after, None, &mut state, 8, 1920.0, &mut out);
    assert!(
        out.for_mix_plan(before.epoch, after.epoch, None)
            .iter()
            .all(|e| matches!(e.kind, EventKind::Param { .. }))
    );
}

mod held_live_keys {
    use super::*;
    use crate::model::routing::Msg;
    use crate::sequencer::render::{OutEvent, render_with_live};

    const PRESS: EventKind = EventKind::NoteOn { pitch: 67, vel: 47 };
    const LOUD: EventKind = EventKind::NoteOn { pitch: 67, vel: 93 };
    const UP: EventKind = EventKind::NoteOff { pitch: 67 };

    /// Check one callback at a time, keeping the renderer and the pending input across blocks.
    fn blocks(capacity: usize) -> impl FnMut(u64, u64, &[EventKind], &[EventKind]) {
        let mut snapshot = snap(120.0, 0.0, BAR, vec![]);
        let mut state = RenderState::default();
        let mut out = Events::with_capacity(capacity);
        move |epoch, plan, input, expected| {
            snapshot.epoch = epoch;
            out.set_mix_plan(plan);
            let live = input.iter().map(|&kind| {
                (
                    epoch,
                    OutEvent {
                        frame: 0,
                        track: TrackId(0),
                        kind,
                    },
                )
            });
            render_with_live(&snapshot, None, &mut state, 64, RATE, &mut out, live);
            // MIDI transmits each physical input during this block, including during handover.
            let midi: Vec<_> = out
                .midi_events(epoch, None)
                .map(|(owner, e)| (owner, e.kind))
                .collect();
            assert_eq!(midi.len(), input.len());
            for &kind in input {
                assert!(
                    midi.contains(&(epoch, kind)),
                    "MIDI lost {kind:?}: {midi:?}"
                );
            }
            let plugin: Vec<_> = out
                .for_mix_plan(plan, epoch, None)
                .iter()
                .map(|e| e.kind)
                .collect();
            assert_eq!(plugin, expected, "snapshot {epoch}, plan {plan}");
        }
    }

    #[test]
    fn only_a_key_still_held_at_plan_adoption_starts_and_uses_its_latest_velocity() {
        let mut block = blocks(8);
        block(8, 7, &[PRESS, UP], &[]);
        block(8, 8, &[], &[]);
        block(9, 8, &[PRESS, UP, LOUD], &[]);
        block(9, 9, &[], &[LOUD]);
        block(9, 9, &[], &[]);
        block(9, 9, &[UP], &[UP]);
        // A release or retrigger in the adoption block supersedes the pending press.
        block(10, 9, &[PRESS], &[]);
        block(10, 10, &[UP], &[UP]);
        block(11, 10, &[PRESS], &[]);
        block(11, 11, &[LOUD], &[LOUD]);
        block(11, 11, &[], &[]);
    }

    #[test]
    fn held_keys_respect_all_notes_off_and_survive_a_pedal_release() {
        for (controller, should_sound) in [(120, false), (123, false), (64, true)] {
            let mut block = blocks(2);
            let cc = EventKind::from_midi(Msg::Control {
                channel: 0,
                controller,
                value: 0,
            })
            .unwrap();
            block(8, 7, &[PRESS], &[]);
            block(8, 7, &[cc], &[]);
            block(8, 8, &[], if should_sound { &[PRESS] } else { &[] });
        }
    }

    #[test]
    fn a_superseded_project_releases_pending_capacity_for_the_next_project() {
        let mut block = blocks(1);
        block(8, 7, &[PRESS], &[]);
        block(9, 7, &[LOUD], &[]);
        block(9, 9, &[], &[LOUD]);
        block(9, 9, &[], &[]);
    }

    #[test]
    fn a_full_first_plan_block_releases_a_key_before_admitting_a_held_attack() {
        let mut block = blocks(1);
        let other_up = EventKind::NoteOff { pitch: 69 };
        block(8, 7, &[PRESS], &[]);
        block(8, 8, &[other_up], &[other_up]);
        block(8, 8, &[], &[PRESS]);
        block(8, 8, &[], &[]);
    }

    #[test]
    fn a_held_key_starts_once_after_a_full_release_block_even_if_pressed_again() {
        use crate::clock::EVENTS;

        let mut snapshot = snap(120.0, 0.0, BAR, vec![n(0, 0, 1, 41)]);
        snapshot.epoch = 8;
        let held = OutEvent {
            frame: 0,
            track: TrackId(1),
            kind: PRESS,
        };
        let louder = OutEvent { kind: LOUD, ..held };
        let lift = OutEvent { kind: UP, ..held };

        for capacity in [2, EVENTS] {
            let other_keys = |down| {
                (0..capacity - 1).map(move |i| {
                    let pitch = (i % 128) as u8;
                    OutEvent {
                        frame: 0,
                        track: TrackId(2 + (i / 128) as u32),
                        kind: if down {
                            EventKind::NoteOn { pitch, vel: 50 }
                        } else {
                            EventKind::NoteOff { pitch }
                        },
                    }
                })
            };
            for repeat in [None, Some(louder)] {
                let mut state = RenderState::default();
                let mut out = Events::with_capacity(capacity);
                let mut block = |state: &mut RenderState, plan, input: &[OutEvent]| {
                    out.set_mix_plan(plan);
                    let live = input.iter().map(|&e| (snapshot.epoch, e));
                    render_with_live(&snapshot, None, state, 64, RATE, &mut out, live);
                    let midi = out
                        .midi_events(snapshot.epoch, None)
                        .map(|(_, e)| e)
                        .collect::<Vec<_>>();
                    let plugin = out.for_mix_plan(plan, snapshot.epoch, None).to_vec();
                    (midi, plugin)
                };

                let (midi, plugin) = block(&mut state, 7, &[held]);
                assert_eq!(midi, [held]);
                assert!(plugin.is_empty());
                // The roll starts in the last slot. Its release must wait until the plan changes.
                state.play_from(0.0);
                let (midi, plugin) = block(&mut state, 7, &other_keys(true).collect::<Vec<_>>());
                assert_eq!(midi.len(), capacity);
                assert!(plugin.is_empty());

                let live = other_keys(false).chain(repeat).collect::<Vec<_>>();
                let (midi, plugin) = block(&mut state, 8, &live);
                let roll_up = OutEvent {
                    frame: 0,
                    track: TrackId(0),
                    kind: EventKind::NoteOff { pitch: 41 },
                };
                let releases = [roll_up]
                    .into_iter()
                    .chain(other_keys(false))
                    .collect::<Vec<_>>();
                assert_eq!(midi, releases);
                assert_eq!(plugin, releases);

                let (midi, plugin) = block(&mut state, 8, &[]);
                assert!(midi.is_empty());
                assert_eq!(plugin, [held], "capacity {capacity}, repeat {repeat:?}");
                let (midi, plugin) = block(&mut state, 8, &[]);
                assert!(midi.is_empty() && plugin.is_empty());
                let (midi, plugin) = block(&mut state, 8, &[lift]);
                assert_eq!(midi, [lift]);
                assert_eq!(plugin, [lift]);
            }
        }
    }
}
