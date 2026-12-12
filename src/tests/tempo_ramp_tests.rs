//! Tempo ramps: the tempo map in closed form, and what agents and edits
//! make of a ramp.

use serde_json::{Value, json};

use crate::command::{Author, Command, Session, apply, digest};
use crate::model::tempo::{seconds_between, tick_after};
use crate::model::{PPQ, TempoChange, tempo_at};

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
