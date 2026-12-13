//! Tempo ramps: the tempo map in closed form, the renderer and the clocks
//! that follow it, and what agents, files and edits make of a ramp.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::command::{Author, Command, Session, apply, digest};
use crate::conductor::Anchor;
use crate::midi::clock_sync::Sender;
use crate::model::routing::Msg;
use crate::model::tempo::{seconds_between, tick_after};
use crate::model::{PPQ, TempoChange, tempo_at};
use crate::sequencer::render::{
    EventKind, Events, FRAME_EPSILON, PlaybackSnapshot, RenderState, bpm_at, compile_playback,
    render_block,
};

const RATE: f64 = 48_000.0;
const BAR: u32 = 3840;
/// 64 bars from 90 to 150 BPM, from the song's start.
const LONG: [TempoChange; 1] = [change(64 * BAR, 150.0, true)];

const fn change(tick: u32, bpm: f64, ramp: bool) -> TempoChange {
    TempoChange { tick, bpm, ramp }
}

fn edit(s: Session, value: Value) -> Session {
    apply(s, &serde_json::from_value(value).unwrap(), &Author::User, 0)
        .unwrap()
        .0
}

/// A timeline at 90 BPM with one clip placed at `start`, its notes at
/// `notes`, ramping to `bpm` by tick `by`, playing.
fn ramped(start: u32, notes: &[u32], by: u32, bpm: f64) -> Session {
    let notes: Vec<Value> = (notes.iter().enumerate())
        .map(|(i, at)| json!({"start": at, "len": 100, "pitch": 40 + i}))
        .collect();
    let mut s = Session::default();
    for cmd in [
        json!({"cmd":"set_tempo","bpm":90.0}),
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"Run","notes":notes}),
        json!({"cmd":"place_clip","clip":1,"start":start,"len":BAR}),
        json!({"cmd":"set_tempo_change","tick":by,"bpm":bpm,"ramp":true}),
        json!({"cmd":"play"}),
    ] {
        s = edit(s, cmd);
    }
    s
}

#[test]
fn a_ramp_takes_its_closed_form_time_and_the_inverse_finds_the_tick_again() {
    // 60 / PPQ * L / (b1 - b0) * ln(b1 / b0)
    let whole = 60.0 / 960.0 * 245_760.0 / 60.0 * (150.0f64 / 90.0).ln();
    let secs = seconds_between(&LONG, 90.0, 0.0, 245_760.0);
    assert!((secs - whole).abs() < 1e-9, "{secs} {whole}");
    let map = [
        change(960, 100.0, false),
        change(4800, 160.0, true),
        change(6000, 160.0, true),
        change(9600, 80.0, true),
        change(12_000, 90.0, false),
    ];
    for (changes, base) in [(&LONG[..], 90.0), (&map[..], 120.0)] {
        for from in [0.0, 960.0, 4321.5, 9600.0] {
            for to in [
                960.0, 4800.0, 5000.25, 9599.0, 12_000.0, 245_760.0, 300_000.0,
            ] {
                let secs = seconds_between(changes, base, from, to);
                if to <= from {
                    assert_eq!(secs, 0.0, "none backwards");
                    continue;
                }
                let back = tick_after(changes, base, from, secs);
                assert!((back - to).abs() < 1e-6, "{from}..{to}: {back}");
            }
        }
    }
}

#[test]
fn the_tempo_runs_on_without_a_jump_through_a_ramp_and_its_ends() {
    let map = [change(960, 100.0, false), change(4800, 160.0, true)];
    // A ramp starts at the point before it: the song's start for the first.
    assert_eq!(tempo_at(&LONG, 90.0, 0.0), 90.0);
    assert_eq!(tempo_at(&LONG, 90.0, 122_880.0), 120.0);
    assert_eq!(tempo_at(&map, 120.0, 959.0), 120.0);
    assert_eq!(tempo_at(&map, 120.0, 960.0), 100.0);
    assert_eq!(tempo_at(&map, 120.0, 2880.0), 130.0);
    assert!((tempo_at(&map, 120.0, 4800.0 - 1e-6) - 160.0).abs() < 1e-6);
    assert_eq!(tempo_at(&map, 120.0, 4800.0), 160.0);
    assert_eq!(tempo_at(&map, 120.0, 1e9), 160.0, "after the last it holds");
    // Time adds up across the points.
    for edge in [960.0, 4800.0] {
        let split =
            seconds_between(&map, 120.0, 100.0, edge) + seconds_between(&map, 120.0, edge, 6000.0);
        let whole = seconds_between(&map, 120.0, 100.0, 6000.0);
        assert!((split - whole).abs() < 1e-12, "{edge}");
        let near = |t: f64| seconds_between(&map, 120.0, 0.0, t);
        assert!((near(edge + 1e-6) - near(edge - 1e-6)).abs() < 1e-8);
    }
}

#[test]
fn steps_take_the_time_they_always_did() {
    let map = [change(200, 60.0, false), change(550, 240.0, false)];
    let rate = |bpm: f64| bpm * f64::from(PPQ) / 60.0;
    let expected = 200.0 / rate(120.0) + 350.0 / rate(60.0) + 100.0 / rate(240.0);
    assert_eq!(seconds_between(&map, 120.0, 0.0, 650.0), expected);
    assert_eq!(tempo_at(&map, 120.0, 549.9), 60.0);
    assert!((tick_after(&map, 120.0, 0.0, expected) - 650.0).abs() < 1e-9);
}

#[test]
fn a_short_span_of_a_ramp_lasts_as_long_as_at_its_average_tempo() {
    for at in [0.0, 1234.5, 100_000.0, 245_750.0] {
        let average = (tempo_at(&LONG, 90.0, at) + tempo_at(&LONG, 90.0, at + 10.0)) / 2.0;
        let approx = 10.0 * 60.0 / (f64::from(PPQ) * average);
        let exact = seconds_between(&LONG, 90.0, at, at + 10.0);
        assert!(((exact - approx) / exact).abs() < 1e-9, "{at}");
    }
}

#[test]
fn blocks_through_a_long_ramp_reach_the_tick_the_tempo_map_gives() {
    // The same straight ramp as one change, or split by points on its line:
    // each point takes effect on its exact sample, so nothing adds up.
    for segments in [1u32, 32, 960] {
        let mut s = ramped(0, &[0], 64 * BAR, 150.0);
        s.project.tempo_changes = (1..=segments)
            .map(|k| {
                let bpm = 90.0 + 60.0 * f64::from(k) / f64::from(segments);
                change(64 * BAR / segments * k, bpm, true)
            })
            .collect();
        let snap = compile_playback(&s.project, &s.perf, None);
        let mut out = Events::with_capacity(64);
        for block in [128, 77] {
            let mut state = RenderState::default();
            state.play_from(0.0);
            // Every 10 seconds; the ramp ends after about 131.
            for checkpoint in 1..=15u64 {
                let until = checkpoint * 10 * RATE as u64;
                while state.sample() < until {
                    let frames = block.min((until - state.sample()) as u32);
                    render_block(&snap, None, &mut state, frames, RATE, &mut out);
                }
                let seconds = state.sample() as f64 / RATE;
                let expected = tick_after(&LONG, 90.0, 0.0, seconds);
                let frame = bpm_at(&snap, expected) * f64::from(PPQ) / 60.0 / RATE;
                let drift = (state.tick() - expected).abs() / frame;
                assert!(
                    drift < 1e-3,
                    "{segments} segments, block {block} at {seconds} s: {drift} frames"
                );
            }
            assert_eq!(bpm_at(&snap, state.tick()), 150.0);
        }
    }
}

#[test]
fn a_song_that_starts_later_ramps_from_its_own_start() {
    let mut s = ramped(0, &[0], 4 * BAR, 150.0);
    s.perf.song.as_mut().unwrap().start = u64::from(BAR);
    let snap = compile_playback(&s.project, &s.perf, None);
    let (mut state, mut out) = (RenderState::default(), Events::with_capacity(64));
    state.play_from(0.0);
    let waits = f64::from(BAR) * 60.0 / (90.0 * f64::from(PPQ));
    for _ in 0..1000 {
        render_block(&snap, None, &mut state, 333, RATE, &mut out);
    }
    let seconds = state.sample() as f64 / RATE - waits;
    let expected = f64::from(BAR) + tick_after(&s.project.tempo_changes, 90.0, 0.0, seconds);
    assert!(
        (state.tick() - expected).abs() < 1e-6,
        "{} {expected}",
        state.tick()
    );
}

/// The samples the note-ons of `snap` start on in blocks of `block` frames,
/// up to sample `total`.
fn onsets(snap: &PlaybackSnapshot, block: u32, total: u64) -> Vec<u64> {
    let (mut state, mut out) = (RenderState::default(), Events::with_capacity(64));
    state.play_from(0.0);
    let mut ons = Vec::new();
    while state.sample() < total {
        let at = state.sample();
        render_block(snap, None, &mut state, block, RATE, &mut out);
        ons.extend(out.as_slice().iter().filter_map(|e| match e.kind {
            EventKind::NoteOn { .. } => Some(at + u64::from(e.frame)),
            _ => None,
        }));
    }
    ons
}

#[test]
fn notes_inside_a_ramp_start_on_the_frame_the_tempo_map_gives() {
    let starts = [0, 1000, 2345, 3001];
    let s = ramped(5 * BAR, &starts, 8 * BAR, 150.0);
    let changes = &s.project.tempo_changes;
    let snap = compile_playback(&s.project, &s.perf, None);
    let expected: Vec<u64> = (starts.iter())
        .map(|&at| {
            let secs = seconds_between(changes, 90.0, 0.0, f64::from(5 * BAR + at));
            (secs * RATE + FRAME_EPSILON) as u64
        })
        .collect();
    let total = (seconds_between(changes, 90.0, 0.0, f64::from(6 * BAR)) * RATE) as u64;
    for block in [64, 77, 128, 1000] {
        assert_eq!(onsets(&snap, block, total), expected, "block {block}");
    }
}

#[test]
fn a_point_on_a_straight_ramp_keeps_the_note_on_it_where_it_was() {
    // 116 to 122 BPM over a bar split at 119 on beat three; 90 to 210 BPM
    // over 10 ticks split at 150 on tick 5. Each note sounds just before
    // the end of a 128-frame block, after the point's fractional sample.
    for (base, (end, to), (at, bpm), heard) in [
        (116.0, (BAR, 122.0), (1920, 119.0), 49_023),
        (90.0, (10, 210.0), (5, 150.0), 127),
    ] {
        let straight = edit(
            ramped(0, &[at], end, to),
            json!({"cmd":"set_tempo","bpm":base}),
        );
        let split = edit(
            straight.clone(),
            json!({"cmd":"set_tempo_change","tick":at,"bpm":bpm,"ramp":true}),
        );
        for block in [128, 77, 1000] {
            let [straight, split] = [&straight, &split].map(|s| {
                let snap = compile_playback(&s.project, &s.perf, None);
                onsets(&snap, block, 60_000)
            });
            assert_eq!(straight, [heard], "{base} BPM, block {block}");
            assert_eq!(split, straight, "{base} BPM split, block {block}");
        }
    }
}

#[test]
fn a_block_s_course_follows_the_tempo_map_through_its_ramp_and_beyond() {
    // One block of 2048 frames: 20 BPM ramping to 400 by tick 40, then steady.
    let s = edit(
        ramped(0, &[40], 40, 400.0),
        json!({"cmd":"set_tempo","bpm":20.0}),
    );
    let (changes, snap) = (
        &s.project.tempo_changes,
        compile_playback(&s.project, &s.perf, None),
    );
    let (mut state, mut out) = (RenderState::default(), Events::with_capacity(64));
    state.play_from(0.0);
    render_block(&snap, None, &mut state, 2048, RATE, &mut out);
    let course = crate::clock::block_end(&snap, &state, 2048, RATE).unwrap();
    for secs in [0.001, 0.0197, 0.02, 0.04, 0.0426, 0.5] {
        let tick = tick_after(changes, 20.0, 0.0, secs);
        assert!((course.tick_at(secs) - tick).abs() < 1e-6, "{secs} s");
        assert!((course.secs_at(tick) - secs).abs() < 1e-9, "tick {tick}");
    }
}

#[test]
fn a_carried_release_still_comes_before_a_note_on_a_ramp_point_in_its_frame() {
    // Bass sounds; the song moves to half a frame before a point on the
    // ramp, where the next note starts in the same first frame.
    let s = edit(
        ramped(0, &[0, 1920], BAR, 122.0),
        json!({"cmd":"set_tempo_change","tick":1920,"bpm":119.0,"ramp":true}),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let (mut state, mut out) = (RenderState::default(), Events::with_capacity(64));
    state.play_from(0.0);
    render_block(&snap, None, &mut state, 128, RATE, &mut out);
    assert_eq!(state.sounding(), 1);
    state.play_from(1920.0 - 0.02);
    render_block(&snap, None, &mut state, 128, RATE, &mut out);
    let kinds: Vec<(u32, EventKind)> = (out.as_slice().iter()).map(|e| (e.frame, e.kind)).collect();
    assert_eq!(
        kinds,
        [
            (0, EventKind::NoteOff { pitch: 40 }),
            (
                0,
                EventKind::NoteOn {
                    pitch: 41,
                    vel: 100
                }
            )
        ]
    );
}

/// What the MIDI clock sends for `snap` over `seconds`: the callback renders
/// blocks of `frames` and publishes an anchor for each, heard `latency`
/// later; the MIDI thread schedules with the newest every millisecond. Each
/// message with the seconds it is due at.
fn clock_out(
    snap: &PlaybackSnapshot,
    frames: u32,
    seconds: u64,
    latency: Duration,
) -> Vec<(f64, Msg)> {
    let origin = Instant::now();
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(64);
    let mut anchors = Vec::new();
    while state.sample() < seconds * RATE as u64 {
        let (tick, at) = (
            state.tick(),
            crate::clock::due(origin, state.sample(), RATE) + latency,
        );
        render_block(snap, None, &mut state, frames, RATE, &mut out);
        anchors.push(Anchor {
            at,
            tick,
            rate: bpm_at(snap, tick) * f64::from(PPQ) / 60.0,
            end: crate::clock::block_end(snap, &state, frames, RATE),
        });
    }
    let mut sender = Sender::default();
    let mut sent = Vec::new();
    for ms in 0..seconds * 1000 {
        let now = origin + Duration::from_millis(ms);
        let newest = anchors.partition_point(|a| a.at <= now + latency) - 1;
        sender.schedule(now, anchors[newest], |at, msg| {
            sent.push(((at - origin).as_secs_f64(), msg));
        });
    }
    sent
}

/// What a device adds at the least: each block is heard a period after the
/// callback renders it, so the clock knows its course before it plays.
fn period(frames: u32) -> Duration {
    Duration::from_secs_f64(f64::from(frames) / RATE)
}

#[test]
fn the_midi_clock_quickens_with_the_ramp_pulse_by_pulse() {
    // 90 to 150 BPM over 4 bars: about 8.2 seconds.
    let s = ramped(0, &[0], 4 * BAR, 150.0);
    let changes = &s.project.tempo_changes;
    let snap = compile_playback(&s.project, &s.perf, None);
    let pulses: Vec<f64> = (clock_out(&snap, 128, 10, period(128)).into_iter())
        .filter_map(|(at, msg)| (msg == Msg::Clock).then_some(at))
        .collect();
    // 40 ticks a pulse; 384 pulses through the ramp; within a frame.
    for (i, due) in pulses.iter().enumerate().take(400) {
        let expected =
            seconds_between(changes, 90.0, 0.0, i as f64 * 40.0) + period(128).as_secs_f64();
        assert!(
            (due - expected).abs() < 1.0 / RATE,
            "pulse {i}: {due} {expected}"
        );
    }
    let gaps: Vec<f64> = pulses.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(
        gaps[..384].windows(2).all(|g| g[1] < g[0]),
        "shorter each pulse"
    );
    assert!((gaps[0] - 60.0 / 90.0 / 24.0).abs() < 1e-4);
    assert!(
        gaps[390..]
            .iter()
            .all(|g| (g - 60.0 / 150.0 / 24.0).abs() < 1e-6)
    );
}

#[test]
fn a_steep_ramp_neither_stops_nor_relocates_the_midi_clock() {
    // From 20 BPM at the start to 400 BPM one tick later, in long blocks.
    let s = edit(
        ramped(0, &[0], 1, 400.0),
        json!({"cmd":"set_tempo","bpm":20.0}),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let pulses = steady_pulses(clock_out(&snap, 512, 2, period(512)));
    // Each pulse within a frame of where the song reaches it, none skipped.
    let changes = &s.project.tempo_changes;
    for (i, at) in pulses.iter().enumerate() {
        let expected =
            seconds_between(changes, 20.0, 0.0, i as f64 * 40.0) + period(512).as_secs_f64();
        assert!(
            (at - expected).abs() < 1.0 / RATE,
            "pulse {i}: {at} {expected}"
        );
    }
    assert!(pulses.len() > 300);
}

/// The pulses of what the clock sent, after checking it only started once.
fn steady_pulses(sent: Vec<(f64, Msg)>) -> Vec<f64> {
    let kinds: Vec<Msg> = sent.iter().map(|&(_, msg)| msg).collect();
    assert_eq!(kinds[0], Msg::Start);
    assert!(kinds[1..].iter().all(|&msg| msg == Msg::Clock), "{kinds:?}");
    (sent.iter())
        .filter_map(|&(at, msg)| (msg == Msg::Clock).then_some(at))
        .collect()
}

#[test]
fn a_pulse_inside_a_long_block_meets_the_note_on_its_tick() {
    // From 20 BPM to 400 BPM by tick 40, where a note sounds after 19.7 ms.
    let s = edit(
        ramped(0, &[40], 40, 400.0),
        json!({"cmd":"set_tempo","bpm":20.0}),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let note = onsets(&snap, 128, 4800)[0] as f64 / RATE;
    assert!((note - 0.0197).abs() < 1e-4, "{note}");
    for frames in [512, 2048] {
        let pulses = steady_pulses(clock_out(&snap, frames, 1, Duration::ZERO));
        assert!(
            (pulses[1] - note).abs() < 1.0 / RATE,
            "{frames} frames: {} {note}",
            pulses[1]
        );
    }
}

#[test]
fn a_pulse_waits_for_the_block_that_renders_its_tick() {
    // 400 BPM through tick 35, 20 BPM from tick 36: the note on tick 40
    // sounds after 18.46 ms, though 400 BPM would reach it after 6.25.
    let mut s = edit(
        ramped(0, &[40], 36, 20.0),
        json!({"cmd":"set_tempo","bpm":400.0}),
    );
    s = edit(
        s,
        json!({"cmd":"set_tempo_change","tick":35,"bpm":400.0,"ramp":false}),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let note = onsets(&snap, 128, 4800)[0] as f64 / RATE;
    assert!((note - 0.018_458).abs() < 1e-5, "{note}");
    for frames in [128, 256, 512] {
        let pulses = steady_pulses(clock_out(&snap, frames, 1, Duration::ZERO));
        assert!(
            (pulses[1] - note).abs() < 1.0 / RATE,
            "{frames} frames: {} {note}",
            pulses[1]
        );
    }
}

#[test]
fn output_latency_neither_stops_nor_moves_the_clock_through_a_steep_ramp() {
    // 400 BPM to 20 BPM over ticks 240 to 241, heard 35 ms after each
    // block of 256 frames is rendered.
    let mut s = edit(
        ramped(0, &[0], 241, 20.0),
        json!({"cmd":"set_tempo","bpm":400.0}),
    );
    s = edit(
        s,
        json!({"cmd":"set_tempo_change","tick":240,"bpm":400.0,"ramp":false}),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let latency = Duration::from_millis(35);
    let pulses = steady_pulses(clock_out(&snap, 256, 2, latency));
    let changes = &s.project.tempo_changes;
    for (i, at) in pulses.iter().enumerate() {
        let expected = seconds_between(changes, 400.0, 0.0, i as f64 * 40.0) + 0.035;
        assert!(
            (at - expected).abs() < 1.0 / RATE,
            "pulse {i}: {at} {expected}"
        );
    }
    assert!(pulses.len() > 15);
}

#[test]
fn link_is_told_one_tempo_the_song_plays_alone_and_only_edits_with_peers() {
    let mut feed = crate::sync::runtime::Feed::default();
    let mut next = |playing, project, peers| feed.next(playing, project, peers);
    assert_eq!(
        next(None, 120.0, false),
        Some(120.0),
        "the project's at first"
    );
    assert_eq!(
        next(Some(150.0), 120.0, false),
        Some(150.0),
        "after a marker"
    );
    assert_eq!(next(Some(150.000_01), 120.0, false), None, "jitter");
    // Editing the project's tempo while the song plays at 150 keeps 150.
    assert_eq!(next(Some(150.0), 130.0, false), None);
    assert_eq!(next(Some(151.0), 130.0, false), Some(151.0), "a ramp");
    assert_eq!(next(None, 130.0, false), Some(130.0), "stopped");
    assert_eq!(next(None, 130.0, false), None);
    // Peers own the tempo: they hear the user's edits only.
    assert_eq!(next(Some(150.0), 130.0, true), None);
    assert_eq!(next(Some(150.0), 131.0, true), Some(131.0));
    assert_eq!(next(Some(150.0), 131.0, false), Some(150.0), "peers left");
}

#[test]
fn agents_read_a_ramp_and_an_edit_of_its_tempo_keeps_it() {
    let s = ramped(0, &[0], 32 * BAR, 150.0);
    let s = edit(
        s,
        json!({"cmd":"set_tempo_change","tick":16 * BAR,"bpm":90.0}),
    );
    let summary = digest::summarize(&s.project, &s.perf, None);
    assert!(
        summary.contains(
            "Tempo changes in the song: 90 BPM from 17.1.000 (tick 61440), \
             90 BPM rising to 150 BPM from 17.1.000 to 33.1.000 (tick 122880)."
        ),
        "{summary}"
    );
    let cmd = |value| serde_json::from_value::<Command>(value).unwrap();
    let slower = cmd(json!({"cmd":"set_tempo_change","tick":32 * BAR,"bpm":60.0}));
    assert_eq!(
        digest::describe(&slower, &s.project),
        "set the tempo to ramp to 60 BPM by tick 122880 of the song"
    );
    let s = apply(s, &slower, &Author::User, 0).unwrap().0;
    assert!(s.project.tempo_changes[1].ramp, "null keeps the ramp");
    assert!(
        digest::summarize(&s.project, &s.perf, None)
            .contains("90 BPM falling to 60 BPM from 17.1.000 to 33.1.000")
    );
    let s = edit(
        s,
        json!({"cmd":"set_tempo_change","tick":32 * BAR,"bpm":60.0,"ramp":false}),
    );
    assert!(!s.project.tempo_changes[1].ramp);
    // A step is written as before, and an older one without the field reads.
    let written = serde_json::to_value(s.project.tempo_changes[1]).unwrap();
    assert_eq!(written, json!({"tick": 122_880, "bpm": 60.0}));
    let read: TempoChange = serde_json::from_value(written).unwrap();
    assert!(!read.ramp);
}

#[test]
fn deleting_time_inside_a_ramp_keeps_the_music_before_the_cut() {
    // 100 to 140 BPM over a bar; its second quarter is cut away.
    let s = edit(
        ramped(0, &[0], BAR, 140.0),
        json!({"cmd":"set_tempo","bpm":100.0}),
    );
    let before = s.project.tempo_changes.clone();
    let s = edit(s, json!({"cmd":"delete_time","from":960,"len":960}));
    let after = &s.project.tempo_changes;
    // Up to the cut nothing changes: tick 480 still plays at 105 BPM.
    assert_eq!(tempo_at(after, 100.0, 480.0), 105.0);
    for x in [0.0, 333.0, 959.0, 959.99] {
        assert_eq!(
            tempo_at(after, 100.0, x),
            tempo_at(&before, 100.0, x),
            "{x}"
        );
    }
    // Then it jumps to the tempo where the cut ended (120 BPM), a tick
    // later, and ramps on from there to 140.
    assert_eq!(
        *after,
        [
            change(960, 110.0, true),
            change(961, 120.0, false),
            change(BAR - 960, 140.0, true)
        ]
    );
}

#[test]
fn deleting_time_before_a_ramp_starts_the_ramp_where_the_cut_was() {
    // 120 BPM, 90 from 960, 120 again from 1920, rising to 160 by 5760: the
    // cut from 500 to 1920 resumes at 120, where the ramp now starts.
    let mut s = edit(
        ramped(0, &[0], 5760, 160.0),
        json!({"cmd":"set_tempo","bpm":120.0}),
    );
    for (tick, bpm) in [(960, 90.0), (1920, 120.0)] {
        s = edit(
            s,
            json!({"cmd":"set_tempo_change","tick":tick,"bpm":bpm,"ramp":false}),
        );
    }
    let s = edit(s, json!({"cmd":"delete_time","from":500,"len":1420}));
    let after = &s.project.tempo_changes;
    assert_eq!(
        *after,
        [change(500, 120.0, false), change(4340, 160.0, true)]
    );
    assert_eq!(tempo_at(after, 120.0, 250.0), 120.0, "not from the start");
}

#[test]
fn a_midi_file_carries_a_ramp_as_a_step_a_quarter() {
    use midly::{MetaMessage, Smf, TrackEventKind};
    let s = edit(
        ramped(0, &[0], BAR, 140.0),
        json!({"cmd":"set_tempo","bpm":100.0}),
    );
    let bytes = crate::midi::file::export(&s.project).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    let ppq = match smf.header.timing {
        midly::Timing::Metrical(ppq) => u32::from(ppq.as_int()),
        midly::Timing::Timecode(..) => panic!("metrical expected"),
    };
    // Seconds a quarter from each quarter on; the later of two on one tick.
    let mut quarters: Vec<(u32, f64)> = Vec::new();
    let mut at = 0;
    for event in &smf.tracks[0] {
        at += event.delta.as_int();
        if let TrackEventKind::Meta(MetaMessage::Tempo(us)) = event.kind {
            quarters.retain(|q| q.0 != at / ppq);
            quarters.push((at / ppq, f64::from(us.as_int()) / 1e6));
        }
    }
    let changes = &s.project.tempo_changes;
    let ramp =
        |q: u32| seconds_between(changes, 100.0, f64::from(q * PPQ), f64::from((q + 1) * PPQ));
    let expected = [
        (0, ramp(0)),
        (1, ramp(1)),
        (2, ramp(2)),
        (3, ramp(3)),
        (4, 60.0 / 140.0),
    ];
    assert_eq!(quarters.len(), expected.len());
    for (got, want) in quarters.iter().zip(expected) {
        assert_eq!(got.0, want.0);
        assert!((got.1 - want.1).abs() < 1e-6, "{got:?} {want:?}");
    }
}

#[test]
fn a_ramp_from_the_start_writes_the_first_tempo_of_an_imported_file() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use midly::{MetaMessage, Smf, TrackEventKind};
    // One track at 96 ticks a quarter: a name, then 120 BPM at tick 0.
    let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01\0\x60".to_vec();
    let track = [
        0, 0xff, 3, 1, b'A', 0, 0xff, 0x51, 3, 0x07, 0xa1, 0x20, 0, 0x90, 60, 100, 96, 0x80, 60, 0,
        0, 0xff, 0x2f, 0,
    ];
    crate::midi::smf::append_track(&mut bytes, &track);
    let mut project = crate::model::Project::default();
    crate::midi::file::import(&mut project, &STANDARD.encode(&bytes)).unwrap();
    let s = edit(
        Session {
            project,
            ..Session::default()
        },
        json!({"cmd":"set_tempo_change","tick":960,"bpm":240.0,"ramp":true}),
    );
    let out = crate::midi::file::export(&s.project).unwrap();
    let smf = Smf::parse(&out).unwrap();
    let mut at_start = Vec::new();
    for track in &smf.tracks {
        let mut at = 0;
        for event in track {
            at += event.delta.as_int();
            if let TrackEventKind::Meta(MetaMessage::Tempo(us)) = event.kind
                && at == 0
            {
                at_start.push(us.as_int());
            }
        }
    }
    // The ramp's first quarter, 120 to 240 BPM: 60 / (120 ln 2) seconds.
    let first = seconds_between(&s.project.tempo_changes, 120.0, 0.0, 960.0);
    assert_eq!(at_start, [(first * 1e6).round() as u32]);
}
