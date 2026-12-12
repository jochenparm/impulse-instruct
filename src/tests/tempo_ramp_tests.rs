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
    EventKind, Events, FRAME_EPSILON, RenderState, bpm_at, compile_playback, render_block,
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
    let s = ramped(0, &[0], 64 * BAR, 150.0);
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut out = Events::with_capacity(64);
    let ramp = seconds_between(&LONG, 90.0, 0.0, f64::from(64 * BAR));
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
            // Nothing adds up through the ramp; its end, as any change,
            // takes effect on the first frame at or after it.
            let limit = if seconds < ramp { 1e-3 } else { 1.0 };
            assert!(
                drift < limit,
                "block {block} at {seconds} s: {drift} frames"
            );
        }
        assert_eq!(bpm_at(&snap, state.tick()), 150.0);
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
    let mut out = Events::with_capacity(64);
    for block in [64, 77, 128, 1000] {
        let mut state = RenderState::default();
        state.play_from(0.0);
        let mut ons = Vec::new();
        while state.sample() < total {
            let at = state.sample();
            render_block(&snap, None, &mut state, block, RATE, &mut out);
            ons.extend(out.as_slice().iter().filter_map(|e| match e.kind {
                EventKind::NoteOn { .. } => Some(at + u64::from(e.frame)),
                _ => None,
            }));
        }
        assert_eq!(ons, expected, "block {block}");
    }
}

#[test]
fn the_midi_clock_quickens_with_the_ramp_pulse_by_pulse() {
    // 90 to 150 BPM over 4 bars: about 8.2 seconds.
    let s = ramped(0, &[0], 4 * BAR, 150.0);
    let changes = &s.project.tempo_changes;
    let snap = compile_playback(&s.project, &s.perf, None);
    // The anchors the audio callback publishes, one a block.
    let origin = Instant::now();
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(64);
    let mut anchors = Vec::new();
    while state.sample() < 10 * RATE as u64 {
        let tick = state.tick();
        anchors.push(Anchor {
            at: origin + Duration::from_secs_f64(state.sample() as f64 / RATE),
            tick,
            rate: bpm_at(&snap, tick) * f64::from(PPQ) / 60.0,
        });
        render_block(&snap, None, &mut state, 128, RATE, &mut out);
    }
    // The MIDI thread sends with the newest anchor, every millisecond.
    let mut sender = Sender::default();
    let mut pulses = Vec::new();
    for ms in 0..10_000 {
        let now = origin + Duration::from_millis(ms);
        let newest = anchors.partition_point(|a| a.at <= now) - 1;
        sender.schedule(now, anchors[newest], |at, msg| {
            if msg == Msg::Clock {
                pulses.push((at - origin).as_secs_f64());
            }
        });
    }
    // 40 ticks a pulse; 384 pulses through the ramp; within a frame.
    for (i, due) in pulses.iter().enumerate().take(400) {
        let expected = seconds_between(changes, 90.0, 0.0, i as f64 * 40.0);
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
fn alone_link_hears_the_tempo_the_song_plays_and_the_projects_once_it_stops() {
    let mut feed = crate::sync::runtime::Feed::default();
    assert_eq!(feed.next(None, 90.0), None, "nothing played yet");
    assert_eq!(feed.next(Some(90.0), 90.0), Some(90.0));
    assert_eq!(feed.next(Some(90.000_01), 90.0), None, "jitter");
    assert_eq!(feed.next(Some(90.01), 90.0), Some(90.01));
    assert_eq!(feed.next(Some(150.0), 90.0), Some(150.0));
    assert_eq!(feed.next(None, 90.0), Some(90.0), "stopped");
    assert_eq!(feed.next(None, 90.0), None);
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
fn deleting_time_inside_a_ramp_keeps_the_tempo_running_on() {
    let ramp = |s: Session| edit(s, json!({"cmd":"set_tempo","bpm":100.0}));
    let s = ramp(ramped(0, &[0], BAR, 140.0));
    let before = s.project.tempo_changes.clone();
    let s = edit(s, json!({"cmd":"delete_time","from":960,"len":960}));
    let after = &s.project.tempo_changes;
    assert_eq!(
        *after,
        [change(960, 120.0, true), change(BAR - 960, 140.0, true)]
    );
    // Up to the cut it ramps on to where the song resumes, at its slope after.
    assert_eq!(
        tempo_at(after, 100.0, 960.0),
        tempo_at(&before, 100.0, 1920.0)
    );
    for x in [0.0, 333.0, 1919.0, 5000.0] {
        let (now, was) = (
            tempo_at(after, 100.0, 960.0 + x),
            tempo_at(&before, 100.0, 1920.0 + x),
        );
        assert!((now - was).abs() < 1e-9, "{x}: {now} {was}");
    }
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
