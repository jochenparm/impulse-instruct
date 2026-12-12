// ─── tests/recording_tests.rs ────────────────────────────────────────────────
// Where the song is in time (the clock's anchor), and takes: notes played
// at known instants land on the ticks heard then.

use std::time::{Duration, Instant};

use crate::command::{At, Author, Command, MAX_CLIP_TICKS, NoteSpec, Session, Transaction};
use crate::conductor::{Anchor, ClockStatus};
use crate::midi::record::{Recording, Take};
use crate::model::{MidiLane, MidiPoint, MidiShape, TrackId, routing::Msg};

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
    let Recording { bars, notes, .. } = take.finish(at(1_000), four()).unwrap();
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
    let Recording { bars, notes, .. } = take.finish(8_000.0, four()).unwrap();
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
        "an empty take makes no clip"
    );

    let mut long = Take::new(TrackId(0));
    long.note_on(0.0, 60, 100);
    long.note_off(10.0, 60);
    long.note_on(f64::from(MAX_CLIP_TICKS) + 10.0, 62, 100);
    long.note_off(f64::from(MAX_CLIP_TICKS) + 20.0, 62);
    // The note past the longest clip is left out; the clip fits the rest.
    let Recording { bars, notes, .. } = long.finish(0.0, four()).unwrap();
    assert_eq!((bars, notes), (1, vec![note(0, 10, 60, 100)]));
}

#[test]
fn expression_and_notes_share_one_take_origin_and_record_as_steps() {
    let mut take = Take::new(TrackId(2));
    let t = f64::from(BAR);
    take.record(0.0, Msg::Clock);
    take.record(
        t + 120.3,
        Msg::Control {
            channel: 4,
            controller: 1,
            value: 30,
        },
    );
    take.record(
        t + 240.0,
        Msg::PitchBend {
            channel: 5,
            value: -8192,
        },
    );
    take.record(
        t + 480.0,
        Msg::Program {
            channel: 0,
            program: 8,
        },
    );
    take.record(
        2.0 * t,
        Msg::NoteOn {
            channel: 7,
            key: 60,
            velocity: 93,
        },
    );
    take.record(
        2.0 * t + 0.6,
        Msg::PolyPressure {
            channel: 7,
            key: 60,
            value: 87,
        },
    );
    take.record(
        2.0 * t + 60.0,
        Msg::ChannelPressure {
            channel: 2,
            value: 70,
        },
    );
    let clip = take.finish(2.0 * t + 120.0, four()).unwrap();
    assert_eq!((clip.track, clip.bars), (TrackId(2), 2));
    assert_eq!(clip.notes, [note(BAR, 120, 60, 93)]);
    for (lane, tick, value) in [
        (MidiLane::Control { controller: 1 }, 120, 30),
        (MidiLane::PitchBend, 240, -8192),
        (MidiLane::Program, 480, 8),
        (MidiLane::PolyPressure { key: 60 }, BAR + 1, 87),
        (MidiLane::ChannelPressure, BAR + 60, 70),
    ] {
        assert_eq!(
            clip.lanes[&lane],
            [MidiPoint::new(tick, value, MidiShape::Step)]
        );
    }
}

fn pressure_take() -> Recording {
    let mut take = Take::new(TrackId(0));
    for (channel, value) in [(0, 12), (1, 120)] {
        take.record(0.0, Msg::ChannelPressure { channel, value });
    }
    take.record(
        f64::from(MAX_CLIP_TICKS),
        Msg::ChannelPressure {
            channel: 0,
            value: 80,
        },
    );
    take.finish(f64::from(MAX_CLIP_TICKS) + 1.0, four())
        .unwrap()
}

#[test]
fn a_controller_only_take_allocates_its_own_clip_at_commit_and_undo_removes_it_all() {
    let (handle, _ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let submit = |cmd| {
        handle
            .submit(Transaction {
                author: Author::User,
                label: "Test edit".into(),
                at: At::Now,
                cmds: vec![cmd],
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap()
    };
    submit(Command::AddTrack {
        name: "Keys".into(),
        role: None,
    });
    let source = handle.view();
    let owner = source.session.project.tracks[0].allocation.clone();
    let take = pressure_take();
    // This earlier edit consumes the ID observed when the take finished.
    submit(Command::AddClip {
        track: TrackId(0),
        name: Some("Existing".into()),
        bars: None,
        notes: None,
        launch: None,
    });
    handle
        .record_take(source.epoch(), owner, 1, take)
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
    let after = handle.view();
    let clips = &after.session.project.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    assert!(clips[0].midi.is_empty());
    assert_eq!((clips[1].name.as_str(), clips[1].len), ("Take 1", BAR));
    assert!(clips[1].notes.is_empty());
    assert_eq!(
        clips[1]
            .midi_lane(MidiLane::ChannelPressure)
            .collect::<Vec<_>>(),
        [MidiPoint::new(0, 120, MidiShape::Step)]
    );
    assert_eq!(
        handle.undo().recv_timeout(wait).unwrap().as_deref(),
        Some("Record")
    );
    let after = handle.view();
    let clips = &after.session.project.tracks[0].clips;
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].name, "Existing");
    assert!(clips[0].midi.is_empty());
}

#[test]
fn a_late_take_cannot_land_on_a_reused_track_number() {
    let (handle, _ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let add = |name: &str| {
        handle
            .submit(Transaction {
                author: Author::User,
                label: "Add track".into(),
                at: At::Now,
                cmds: vec![Command::AddTrack {
                    name: name.into(),
                    role: None,
                }],
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
    };
    add("Keys");
    let source = handle.view();
    let owner = source.session.project.tracks[0].allocation.clone();
    handle.undo().recv_timeout(wait).unwrap().unwrap();
    add("Strings");
    let replacement = handle.view();
    assert_eq!(replacement.session.project.tracks[0].id, TrackId(0));
    let reply = handle.record_take(source.epoch(), owner, 1, pressure_take());
    assert!(reply.recv_timeout(wait).unwrap().is_err());
    let after = handle.view();
    assert_eq!(after.session.project.rev, replacement.session.project.rev);
    assert!(after.session.project.tracks[0].clips.is_empty());
}
