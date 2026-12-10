// ─── tests/midi_monitor_tests.rs ─────────────────────────────────────────────
// The MIDI monitor: statistics per port (an incoming clock's tempo and
// jitter, notes left hanging, counts), its filter, its bounded log and its
// capture file.

use std::time::{Duration, Instant};

use crate::midi::monitor::{Dir, Filter, LOG, Monitor, Record, Tap, clock_stats, stats};
use crate::model::routing::{Kind, Match, Msg};

/// Nanoseconds between clock ticks at `bpm`.
fn spacing(bpm: f64) -> f64 {
    60e9 / (bpm * 24.0)
}

fn record(at: u64, port: i32, msg: Msg) -> Record {
    Record {
        seq: 0,
        at,
        dir: Dir::In,
        client: 20,
        port,
        msg: crate::midi::monitor::Observed::Midi(msg),
        parameter: None,
        decoded: None,
        sysex: Vec::new(),
    }
}

fn on(key: u8) -> Msg {
    Msg::NoteOn {
        channel: 0,
        key,
        velocity: 100,
    }
}

#[test]
fn a_steady_clock_reads_as_its_tempo_and_an_uneven_one_as_its_jitter() {
    let steady: Vec<u64> = (0..97)
        .map(|i| (i as f64 * spacing(120.0)) as u64)
        .collect();
    let clock = clock_stats(&steady).unwrap();
    assert_eq!(clock.ticks, 97);
    assert!((clock.bpm - 120.0).abs() < 1e-3, "{clock:?}");
    assert!(clock.jitter_ms < 1e-3 && clock.worst_ms < 1e-3, "{clock:?}");

    // Every other tick a millisecond late, the next one on time again.
    let uneven: Vec<u64> = (0..97)
        .map(|i| (i as f64 * spacing(120.0)) as u64 + if i % 2 == 1 { 1_000_000 } else { 0 })
        .collect();
    let clock = clock_stats(&uneven).unwrap();
    assert!((clock.bpm - 120.0).abs() < 0.1, "{clock:?}");
    assert!((clock.jitter_ms - 1.0).abs() < 0.02, "{clock:?}");
    assert!((clock.worst_ms - 1.0).abs() < 0.02, "{clock:?}");
    assert_eq!(clock_stats(&[5]), None, "one tick has no spacing");
}

#[test]
fn a_clock_that_stops_and_starts_is_measured_from_its_last_start() {
    let mut records: Vec<Record> = (0..48)
        .map(|i| record((i as f64 * spacing(100.0)) as u64, 0, Msg::Clock))
        .collect();
    let resume = records.last().unwrap().at + 2_000_000_000;
    records.extend(
        (0..48).map(|i| record(resume + (i as f64 * spacing(140.0)) as u64, 0, Msg::Clock)),
    );
    let ports = stats(&records, resume, u64::MAX);
    let clock = ports[0].clock.unwrap();
    assert_eq!(clock.ticks, 48);
    assert!((clock.bpm - 140.0).abs() < 0.01, "{clock:?}");
    assert_eq!(ports[0].messages, 96);
    assert_eq!(ports[0].kinds["clock"], 96);
}

#[test]
fn notes_left_hanging_are_found_per_port() {
    let s = 1_000_000_000;
    let off = |key| Msg::NoteOff {
        channel: 0,
        key,
        velocity: 0,
    };
    let records = [
        record(0, 0, on(60)),
        record(s / 2, 0, off(60)),
        record(s / 2, 0, on(62)),
        record(3 * s, 0, on(64)),
        record(0, 1, on(60)),
        record(
            s,
            1,
            Msg::Control {
                channel: 0,
                controller: 64,
                value: 127,
            },
        ),
    ];
    let ports = stats(&records, 3 * s + s / 2, s);
    let hanging: Vec<(i32, Vec<u8>)> = ports
        .iter()
        .map(|p| (p.port, p.hanging.iter().map(|h| h.key).collect()))
        .collect();
    // 62 has hung for 3 s; 64 only for half a second.
    assert_eq!(hanging, [(0, vec![62]), (1, vec![60])]);
    assert_eq!(ports[1].kinds["control"], 1);
    assert_eq!(ports[0].clock, None);
}

#[test]
fn the_filter_uses_the_routes_match_a_way_and_a_port() {
    let notes_in = Filter {
        when: Match {
            kinds: Some(vec![Kind::Note]),
            ..Match::default()
        },
        dir: Some(Dir::In),
        client: Some(20),
        port: None,
    };
    let note = record(0, 3, on(60));
    assert!(notes_in.keeps(&note));
    assert!(!notes_in.keeps(&Record {
        dir: Dir::Out,
        ..note.clone()
    }));
    assert!(!notes_in.keeps(&Record { client: 21, ..note }));
    assert!(!notes_in.keeps(&record(0, 3, Msg::Clock)));
    assert!(Filter::default().keeps(&record(0, 3, Msg::Clock)));
}

#[test]
fn the_log_keeps_the_newest_numbers_them_and_captures_to_a_file() {
    let monitor = Monitor::default();
    let file = std::env::temp_dir().join(format!("km-capture-{}.jsonl", std::process::id()));
    monitor.capture(Some(file.clone())).unwrap();
    let start = Instant::now();
    let tap = |i: u64| Tap {
        at: start + Duration::from_micros(i),
        dir: Dir::In,
        client: 20,
        port: 0,
        msg: crate::midi::monitor::Observed::Midi(Msg::Clock),
        parameter: None,
        profile: None,
        sysex: Vec::new(),
    };
    monitor.push((0..3).map(tap));
    monitor.capture(None).unwrap();
    monitor.push((3..LOG as u64 + 10).map(tap));
    let lines = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let captured: Vec<Record> = lines
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let seqs: Vec<u64> = captured.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, [1, 2, 3], "only while capturing");

    let all = monitor.since(0, &Filter::default(), usize::MAX);
    assert_eq!(all.len(), LOG);
    assert_eq!(all.first().unwrap().seq, 11, "the oldest made room");
    let newest = monitor.since(LOG as u64, &Filter::default(), 4);
    let seqs: Vec<u64> = newest.iter().map(|r| r.seq).collect();
    assert_eq!(
        seqs,
        [
            LOG as u64 + 7,
            LOG as u64 + 8,
            LOG as u64 + 9,
            LOG as u64 + 10
        ]
    );
}

#[test]
fn the_monitor_shows_notes_by_name_and_channels_from_one() {
    use crate::ui::monitor::describe;
    let lines = [
        describe(&on(60)),
        describe(&Msg::NoteOff {
            channel: 9,
            key: 61,
            velocity: 0,
        }),
        describe(&Msg::Control {
            channel: 15,
            controller: 74,
            value: 127,
        }),
        describe(&Msg::Clock),
    ];
    assert_eq!(
        lines,
        [
            "ch1  note on   C4   100",
            "ch10 note off  C#4",
            "ch16 cc 74     127",
            "clock"
        ]
    );
}
