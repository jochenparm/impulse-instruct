//! Meter changes: bar math across them, the command, where bar-line edits
//! land, a jam's sections, MIDI files and rendering with a ramp.

use std::time::Duration;

use serde_json::{Value, json};

use crate::command::{At, Author, Command, Session, Transaction, apply, apply_tx, digest};
use crate::conductor::ClockMsg;
use crate::model::tempo::seconds_between;
use crate::model::{Meter, MeterChange, Project, SongTransport, TrackId};
use crate::sequencer::render::{
    EventKind, Events, FRAME_EPSILON, PlaybackSnapshot, RenderState, compile_playback, render_block,
};

const BAR: u64 = 3840;
const RATE: f64 = 48_000.0;
/// 4/4 for bars 1 and 2, 7/8 for bars 3 and 4, 3/4 from bar 5: bars start
/// on 0, 3840, 7680, 11040, 14400, 17280.
const CHANGES: [MeterChange; 2] = [
    MeterChange {
        bar: 3,
        num: 7,
        den: 8,
    },
    MeterChange {
        bar: 5,
        num: 3,
        den: 4,
    },
];

fn meter(start: u64) -> Meter<'static> {
    Meter {
        num: 4,
        den: 4,
        changes: &CHANGES,
        start,
        cycle: None,
    }
}

fn edit(s: Session, value: Value) -> Session {
    apply(s, &serde_json::from_value(value).unwrap(), &Author::User, 0)
        .unwrap()
        .0
}

fn edits(values: impl IntoIterator<Item = Value>) -> Session {
    values.into_iter().fold(Session::default(), edit)
}

#[test]
fn bars_positions_and_bar_lines_run_through_four_four_seven_eight_and_three_four() {
    let m = meter(0);
    let starts = [0, 3840, 7680, 11_040, 14_400, 17_280];
    for (bar, &tick) in starts.iter().enumerate() {
        assert_eq!(m.tick_of_bar(bar as u64), tick, "bar {bar}");
        assert_eq!(m.bar_of(tick), bar as u64);
        assert_eq!(m.bar_start(tick + 1), tick);
    }
    let lengths: Vec<u64> = (0..6).map(|b| m.ticks_per_bar(b)).collect();
    assert_eq!(lengths, [3840, 3840, 3360, 3360, 2880, 2880]);
    assert_eq!(m.bar_of(11_039), 2);
    assert_eq!(m.next_bar(7680.0), 11_040, "strictly after a bar line");
    assert_eq!(m.next_bar(14_399.5), 14_400);
    assert_eq!(m.next_bar(-5.0), 0);
    assert_eq!(m.signature_at(12_000), (7, 8));
    assert_eq!(m.signature_at(20_000), (3, 4));
    assert_eq!(m.position(11_040 + 960 + 5), "4.2.005");
    assert_eq!(m.position(14_400), "5.1.000");
    // A song that starts on bar 3 of the clock: its bar 3 is the clock's 5th.
    let late = meter(2 * BAR);
    assert_eq!(late.bar_of(BAR), 1, "before the song, the project's bars");
    assert_eq!(late.tick_of_bar(4), 2 * BAR + 7680);
    assert_eq!(late.next_bar(2.0 * BAR as f64 + 7680.0), 2 * BAR + 11_040);
    // One that starts mid-bar cuts the bar it starts in short.
    let mid = meter(1000);
    assert_eq!(mid.next_bar(500.0), 1000);
    assert_eq!(mid.bar_of(1000), 1);
    assert_eq!(mid.tick_of_bar(3), 1000 + 7680);
}

#[test]
fn meter_changes_are_set_replaced_removed_and_read_by_agents() {
    let s = edits([
        json!({"cmd":"set_meter_change","bar":5,"num":3,"den":4}),
        json!({"cmd":"set_meter_change","bar":3,"num":5,"den":8}),
        json!({"cmd":"set_meter_change","bar":3,"num":7,"den":8}),
    ]);
    assert_eq!(s.project.meter_changes, CHANGES);
    let summary = digest::summarize(&s.project, &s.perf, None);
    assert!(
        summary.contains("Meter changes in the song: 7/8 from bar 3, 3/4 from bar 5."),
        "{summary}"
    );
    let cmd = |value| serde_json::from_value::<Command>(value).unwrap();
    let set = cmd(json!({"cmd":"set_meter_change","bar":17,"num":7,"den":8}));
    assert_eq!(
        digest::describe(&set, &s.project),
        "set the time signature to 7/8 from bar 17 of the song"
    );
    for refused in [
        json!({"cmd":"set_meter_change","bar":1,"num":3,"den":4}),
        json!({"cmd":"set_meter_change","bar":0,"num":3,"den":4}),
        json!({"cmd":"set_meter_change","bar":4,"num":5,"den":3}),
        json!({"cmd":"set_meter_change","bar":4,"num":5,"den":null}),
        json!({"cmd":"set_meter_change","bar":4,"num":null,"den":null}),
    ] {
        assert!(
            apply(s.clone(), &cmd(refused.clone()), &Author::User, 0).is_err(),
            "{refused}"
        );
    }
    let s = edit(
        s,
        json!({"cmd":"set_meter_change","bar":5,"num":null,"den":null}),
    );
    assert_eq!(s.project.meter_changes, CHANGES[..1]);
    // A file holds them in order; one without them reads as before.
    let mut project = s.project.clone();
    project.meter_changes = vec![CHANGES[1], CHANGES[0]];
    assert!(crate::command::check::check(&project).is_err());
    let written = serde_json::to_value(Project::default()).unwrap();
    assert!(written.get("meter_changes").is_none());
}

/// A song playing the timeline from tick 0 at `tick`, 7/8 from bar 3.
fn playing_at(tick: f64, song: bool) -> (crate::conductor::Handle, crate::conductor::ClockPorts) {
    let mut session = edits([json!({"cmd":"set_meter_change","bar":3,"num":7,"den":8})]);
    session.perf.playing = true;
    session.perf.song = song.then(|| SongTransport {
        timeline: true,
        ..SongTransport::default()
    });
    let (handle, ports, _thread) = crate::conductor::spawn(session, Box::new(|_| true));
    handle.shared().clock.set(true, tick);
    (handle, ports)
}

fn landing(
    (handle, _ports): (crate::conductor::Handle, crate::conductor::ClockPorts),
) -> Option<u64> {
    let done = handle
        .submit(Transaction {
            author: Author::User,
            label: "Swing".into(),
            at: At::NextBar,
            cmds: vec![Command::SetSwing { swing: 0.5 }],
        })
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    done.landing_bar
}

#[test]
fn a_bar_line_edit_lands_on_the_bar_line_of_the_meter_playing() {
    // In bar 3 (7/8), 100 ticks before its end; in 4/4 the line would be 11520.
    assert_eq!(landing(playing_at(10_940.0, true)), Some(11_040));
    // Outside a song the project's time signature holds.
    assert_eq!(landing(playing_at(11_420.0, false)), Some(11_520));
}

#[test]
fn a_jam_section_of_bars_spans_the_ticks_of_its_meter() {
    // The timeline ends after two bars of 4/4; 7/8 from bar 3.
    let s = edits([
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"A"}),
        json!({"cmd":"place_clip","clip":1,"start":0,"len":2 * BAR}),
        json!({"cmd":"add_scene","name":"Next"}),
        json!({"cmd":"set_scene_clip","scene":2,"track":0,"clip":1}),
        json!({"cmd":"set_meter_change","bar":3,"num":7,"den":8}),
        json!({"cmd":"play"}),
    ]);
    let launch = crate::agent::jam::launch(crate::model::SceneId(2), "Next", 4);
    let s = apply_tx(s, &launch, 2 * BAR).unwrap().session;
    let placed = s.project.track(TrackId(0)).unwrap().timeline[1];
    assert_eq!((placed.start, placed.len), (7680, 4 * 3360));
    // The jam counts the section from bar 2 (from 0) to its switch bar 6.
    let state = crate::agent::schedule::JamState {
        section_start: 2,
        section_bars: 4,
        ..Default::default()
    };
    let snap = compile_playback(&s.project, &s.perf, None);
    let bars = snap.bars();
    assert_eq!(
        bars.tick_of_bar(u64::from(state.switch_bar())),
        u64::from(placed.end())
    );
}

#[test]
fn inserting_and_deleting_time_keep_meter_changes_on_their_music() {
    let s = edits([
        json!({"cmd":"set_meter_change","bar":3,"num":7,"den":8}),
        json!({"cmd":"set_meter_change","bar":5,"num":3,"den":4}),
    ]);
    // Two bars of 4/4 before bar 3: the changes move two bars on.
    let later = edit(
        s.clone(),
        json!({"cmd":"insert_time","at":3840,"len":2 * BAR}),
    );
    let bars: Vec<u32> = later.project.meter_changes.iter().map(|c| c.bar).collect();
    assert_eq!(bars, [5, 7]);
    // Cutting bars 2 and 3 resumes in 7/8 where the cut was, then 3/4.
    let cut = edit(
        s,
        json!({"cmd":"delete_time","from":3840,"len":3840 + 3360}),
    );
    assert_eq!(
        cut.project.meter_changes,
        [
            MeterChange {
                bar: 2,
                num: 7,
                den: 8
            },
            MeterChange {
                bar: 3,
                num: 3,
                den: 4
            }
        ]
    );
}

#[test]
fn a_midi_file_carries_the_meter_changes_and_keeps_them_through_a_round_trip() {
    use midly::{MetaMessage, Smf, TrackEventKind};
    let s = edits([
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"A","notes":[{"start":0,"len":100,"pitch":40}]}),
        json!({"cmd":"place_clip","clip":1,"start":0,"len":6 * BAR}),
        json!({"cmd":"set_meter_change","bar":3,"num":7,"den":8}),
        json!({"cmd":"set_meter_change","bar":5,"num":3,"den":4}),
    ]);
    let meters = |bytes: &[u8]| {
        let smf = Smf::parse(bytes).unwrap();
        let ppq = match smf.header.timing {
            midly::Timing::Metrical(ppq) => u32::from(ppq.as_int()),
            midly::Timing::Timecode(..) => panic!("metrical expected"),
        };
        let mut found = Vec::new();
        for track in &smf.tracks {
            let mut at = 0;
            for event in track {
                at += event.delta.as_int();
                if let TrackEventKind::Meta(MetaMessage::TimeSignature(num, den, ..)) = event.kind {
                    found.push((at * 960 / ppq, num, 1u8 << den));
                }
            }
        }
        found
    };
    let bytes = crate::midi::file::export(&s.project).unwrap();
    let expected = [(0, 4, 4), (7680, 7, 8), (14_400, 3, 4)];
    assert_eq!(meters(&bytes), expected);
    let mut imported = Project::default();
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes);
    crate::midi::file::import(&mut imported, &data).unwrap();
    assert_eq!(crate::midi::file::export(&imported).unwrap(), bytes);
    let renamed = edit(
        Session {
            project: imported,
            ..Session::default()
        },
        json!({"cmd":"rename_track","track":0,"name":"Low"}),
    );
    assert_eq!(
        meters(&crate::midi::file::export(&renamed.project).unwrap()),
        expected
    );
    // The project's own meter changes replace the file's.
    let own = edit(
        renamed,
        json!({"cmd":"set_meter_change","bar":4,"num":5,"den":8}),
    );
    assert_eq!(
        meters(&crate::midi::file::export(&own.project).unwrap()),
        [(0, 4, 4), (3 * 3840, 5, 8)]
    );
}

#[test]
fn link_takes_the_bar_playing_as_its_quantum() {
    use crate::sync::runtime::bar_beats;
    assert_eq!(bar_beats(meter(0), 1920.0), (4.0, 2.0));
    // A beat into bar 4 (7/8): bars of 3.5 beats, each on a multiple of 3.5.
    assert_eq!(bar_beats(meter(0), 12_000.0), (3.5, 3.0 * 3.5 + 1.0));
}

#[test]
fn a_take_starts_on_the_bar_line_of_the_meter_it_was_played_in() {
    let mut take = crate::midi::record::Take::new(TrackId(0));
    take.note_on(12_000.0, 60, 100);
    take.note_off(12_100.0, 60);
    let notes = take.finish(12_100.0, meter(0)).unwrap().notes;
    // Bar 4 (7/8) starts on 11040; in 4/4 the line would be 11520.
    assert_eq!(notes[0].start, 12_000 - 11_040);
}

#[test]
fn a_song_chain_in_two_meters_renders_exactly_through_a_ramp() {
    // Slot 1: two bars (4/4, then 7/8 from bar 2); slot 2 launches on the
    // line of bar 3, at 3840 + 3360. The tempo ramps from 90 to 150 throughout.
    let s = edits([
        json!({"cmd":"set_tempo","bpm":90.0}),
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"A","notes":[{"start":0,"len":100,"pitch":40}]}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"B","notes":[{"start":0,"len":100,"pitch":50},{"start":480,"len":100,"pitch":51}]}),
        json!({"cmd":"add_scene","name":"One"}),
        json!({"cmd":"set_scene_clip","scene":3,"track":0,"clip":1}),
        json!({"cmd":"add_scene","name":"Two"}),
        json!({"cmd":"set_scene_clip","scene":4,"track":0,"clip":2}),
        json!({"cmd":"set_song","slots":[{"scene":3,"bars":2},{"scene":4,"bars":2}],"looped":false}),
        json!({"cmd":"set_meter_change","bar":2,"num":7,"den":8}),
        json!({"cmd":"set_tempo_change","tick":13_920,"bpm":150.0,"ramp":true}),
        json!({"cmd":"play_song"}),
    ]);
    let changes = &s.project.tempo_changes;
    let snap = compile_playback(&s.project, &s.perf, None);
    // The plugins' transport reads the bar it is in from the snapshot.
    assert_eq!(snap.bars().signature_at(8000), (7, 8));
    let frame = |tick: u64| {
        (seconds_between(changes, 90.0, 0.0, tick as f64) * RATE + FRAME_EPSILON) as u64
    };
    let expected: Vec<(u64, u8)> = [
        (0, 40),
        (3840, 40),
        (7200, 50),
        (7680, 51),
        (11_040, 50),
        (11_520, 51),
    ]
    .into_iter()
    .map(|(tick, pitch)| (frame(tick), pitch))
    .collect();
    let mut out = Events::with_capacity(64);
    for block in [64, 77, 1000] {
        let mut state = RenderState::default();
        state.play_from(0.0);
        let mut ons = Vec::new();
        while state.playing {
            let at = state.sample();
            render_block(&snap, None, &mut state, block, RATE, &mut out);
            ons.extend(out.as_slice().iter().filter_map(|e| match e.kind {
                EventKind::NoteOn { pitch, .. } => Some((at + u64::from(e.frame), pitch)),
                _ => None,
            }));
        }
        assert_eq!(ons, expected, "block {block}");
    }
}

#[test]
fn a_second_bar_line_edit_keeps_the_landing_the_first_was_promised() {
    // 4/4 at 300 BPM, in bar 2: a change to 7/8 from bar 2 lands on 7680,
    // the line of the 4/4 still sounding, and so does the edit after it.
    let mut session = edits([json!({"cmd":"set_tempo","bpm":300.0})]);
    session.perf.playing = true;
    session.perf.song = Some(SongTransport {
        timeline: true,
        ..SongTransport::default()
    });
    let (handle, _ports, _thread) = crate::conductor::spawn(session, Box::new(|_| true));
    handle.shared().clock.set(true, 7000.0);
    let landing = |cmd: Value| {
        let tx = Transaction {
            author: Author::User,
            label: "Edit".into(),
            at: At::NextBar,
            cmds: vec![serde_json::from_value(cmd).unwrap()],
        };
        let done = handle.submit(tx).recv_timeout(Duration::from_secs(3));
        done.unwrap().unwrap().landing_bar
    };
    let meter = landing(json!({"cmd":"set_meter_change","bar":2,"num":7,"den":8}));
    let swing = landing(json!({"cmd":"set_swing","swing":0.5}));
    assert_eq!((meter, swing), (Some(7680), Some(7680)));
    // Too near that line for another: it waits, and the line keeps its edits.
    handle.shared().clock.set(true, 7675.0);
    let _waiting = handle.submit(Transaction {
        author: Author::User,
        label: "Later".into(),
        at: At::NextBar,
        cmds: vec![Command::SetSwing { swing: 0.25 }],
    });
    let now = Transaction {
        author: Author::User,
        label: "Brief".into(),
        at: At::Now,
        cmds: vec![Command::SetBrief { text: "x".into() }],
    };
    handle
        .submit(now)
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    let upcoming = handle.view().upcoming.as_ref().map(|u| u.landing_bar);
    assert_eq!(upcoming, Some(7680));
}

#[test]
fn a_take_keeps_a_pickup_played_before_the_song_started() {
    let mut take = crate::midi::record::Take::new(TrackId(0));
    take.note_on(-120.0, 60, 100);
    take.note_off(-60.0, 60);
    take.note_on(0.0, 62, 100);
    take.note_off(60.0, 62);
    let notes = take.finish(60.0, meter(0)).unwrap().notes;
    let kept: Vec<(u32, u32)> = notes.iter().map(|n| (n.start, n.len)).collect();
    assert_eq!(kept, [(3720, 60), (3840, 60)]);
}

#[test]
fn inserting_time_refuses_to_push_a_meter_change_past_the_last_bar() {
    let s = edits([json!({"cmd":"set_meter_change","bar":u32::MAX,"num":7,"den":8})]);
    let insert = serde_json::from_value(json!({"cmd":"insert_time","at":0,"len":3840})).unwrap();
    assert!(apply(s, &insert, &Author::User, 0).is_err());
}

#[test]
fn inserting_part_of_a_bar_keeps_two_meter_changes_that_round_to_one_bar() {
    // 3/4 at bar 2 and 7/8 at bar 3; a quarter before both moves 3/4 onto
    // the line of bar 3 (7680) and 7/8 onto that same line.
    let s = edits([
        json!({"cmd":"set_meter_change","bar":2,"num":3,"den":4}),
        json!({"cmd":"set_meter_change","bar":3,"num":7,"den":8}),
    ]);
    let later = edit(s, json!({"cmd":"insert_time","at":0,"len":960}));
    let kept: Vec<(u32, u8, u8)> = (later.project.meter_changes.iter())
        .map(|c| (c.bar, c.num, c.den))
        .collect();
    assert_eq!(kept, [(3, 3, 4), (4, 7, 8)], "both, in order");
}

#[test]
fn a_looped_song_keeps_its_meter_on_every_pass() {
    // A loop of four bars, 4/4, 7/8, 4/4, 4/4: 14880 ticks a pass.
    let s = edits([
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"A","notes":[{"start":0,"len":100,"pitch":40}]}),
        json!({"cmd":"place_clip","clip":1,"start":0,"len":14_880}),
        json!({"cmd":"set_loop_region","region":{"start":0,"end":14_880}}),
        json!({"cmd":"set_meter_change","bar":2,"num":7,"den":8}),
        json!({"cmd":"set_meter_change","bar":3,"num":4,"den":4}),
        json!({"cmd":"play"}),
    ]);
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut bars = Vec::new();
    for pass in 0..3u64 {
        for (start, signature) in [
            (0, (4, 4)),
            (3840, (7, 8)),
            (7200, (4, 4)),
            (11_040, (4, 4)),
        ] {
            bars.push((pass * 14_880 + start, signature));
        }
    }
    let meter = snap.bars();
    for (bar, &(start, signature)) in bars.iter().enumerate() {
        assert_eq!(meter.tick_of_bar(bar as u64), start, "bar {bar}");
        assert_eq!(meter.bar_of(start), bar as u64);
        assert_eq!(meter.signature_at(start), signature);
    }
    // The plugins' transport, block by block through three passes.
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(64);
    while state.tick() < 3.0 * 14_880.0 {
        let tick = state.tick();
        let (bar, start, signature) = snap.bar_at(tick);
        let expected = bars.partition_point(|b| b.0 as f64 <= tick) - 1;
        assert_eq!(
            (bar, start, signature),
            (expected as u64, bars[expected].0, bars[expected].1),
            "at tick {tick}"
        );
        render_block(&snap, None, &mut state, 128, RATE, &mut out);
    }
    // A loop from bar 2 has the bars of bars 2 to 4 on each later pass.
    let late = snap.bars().looped(3840, 14_880);
    let starts: Vec<u64> = (3..9).map(|b| late.tick_of_bar(b)).collect();
    assert_eq!(starts, [11_040, 14_880, 18_240, 22_080, 25_920, 29_280]);
    for (bar, start) in (3..).zip(starts) {
        assert_eq!(late.bar_of(start), bar);
        assert_eq!(late.bar_of(start - 1), bar - 1);
    }
    assert_eq!(late.signature_at(15_000), (7, 8));
    // A loop within one bar starts a bar each time it begins again.
    let short = Meter {
        changes: &[],
        ..snap.bars()
    }
    .looped(100, 550);
    assert_eq!(short.next_bar(600.0), 1000);
    assert_eq!(short.bar_of(999), 1);
}
#[test]
fn an_edit_too_late_for_the_promised_line_waits_for_it_to_pass() {
    // Bars of 1/16 at 300 BPM: 240 ticks, 50 ms.
    let mut session = edits([
        json!({"cmd":"set_tempo","bpm":300.0}),
        json!({"cmd":"set_meter","num":1,"den":16}),
    ]);
    session.perf.playing = true;
    let (handle, _ports, _thread) = crate::conductor::spawn(session, Box::new(|_| true));
    let submit = |at: At, cmd: Command| {
        let tx = Transaction {
            author: Author::User,
            label: "Edit".into(),
            at,
            cmds: vec![cmd],
        };
        handle.submit(tx)
    };
    handle.shared().clock.set(true, 7000.0);
    let first = submit(At::NextBar, Command::SetSwing { swing: 0.5 });
    let first = first.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    assert_eq!(first.landing_bar, Some(7200));
    // 1 ms before that line: the next edit can only reach the one after.
    handle.shared().clock.set(true, 7195.0);
    let second = submit(At::NextBar, Command::SetSwing { swing: 0.25 });
    let brief = Command::SetBrief { text: "x".into() };
    let now = submit(At::Now, brief).recv_timeout(Duration::from_secs(3));
    now.unwrap().unwrap();
    assert!(second.try_recv().is_err(), "it waits for 7200 to pass");
    let upcoming = handle.view().upcoming.as_ref().map(|u| u.landing_bar);
    assert_eq!(upcoming, Some(7200));
}

/// A conductor playing `session` (a timeline), its clock held at `tick`, and
/// a way to submit one command as a transaction.
fn held_at(
    mut session: Session,
    tick: f64,
) -> (crate::conductor::Handle, crate::conductor::ClockPorts) {
    session.perf.playing = true;
    let (handle, ports, _thread) = crate::conductor::spawn(session, Box::new(|_| true));
    handle.shared().clock.set(true, tick);
    (handle, ports)
}

fn landed(handle: &crate::conductor::Handle, at: At, cmd: Value) -> Option<u64> {
    let tx = Transaction {
        author: Author::User,
        label: "Edit".into(),
        at,
        cmds: vec![serde_json::from_value(cmd).unwrap()],
    };
    let done = handle.submit(tx).recv_timeout(Duration::from_secs(3));
    done.expect("an answer").unwrap().landing_bar
}

#[test]
fn a_bar_line_edit_lands_in_a_loop_shorter_than_the_lead_it_needs() {
    // A loop of 48 ticks at 120 BPM: a line every 25 ms, each too near.
    let session = edits([
        json!({"cmd":"set_loop_region","region":{"start":0,"end":48}}),
        json!({"cmd":"play"}),
    ]);
    let (handle, _ports) = held_at(session, 1000.0);
    let landing = landed(&handle, At::NextBar, json!({"cmd":"set_swing","swing":0.5}));
    // 1008 and 1056 are under 30 ms away; 1104 is the first it can reach.
    assert_eq!(landing, Some(1104));
}

#[test]
fn a_prepared_loop_counts_only_once_it_lands() {
    // 4/4 in a loop from 0 to 5000: at 8740 the second pass is in bar 3
    // (from 5000), whose line after is 8840.
    let session = edits([
        json!({"cmd":"set_loop_region","region":{"start":0,"end":5000}}),
        json!({"cmd":"play"}),
    ]);
    let (handle, _ports) = held_at(session, 8740.0);
    let shorter = json!({"cmd":"set_loop_region","region":{"start":0,"end":1000}});
    assert_eq!(landed(&handle, At::NextBar, shorter), Some(8840));
    let view = handle.view();
    assert_eq!(view.bars(8740.0).position(8740), "3.4.860");
    handle.shared().clock.set(true, 8750.0);
    let swing = json!({"cmd":"set_swing","swing":0.5});
    assert_eq!(landed(&handle, At::NextBar, swing), Some(8840));
}

#[test]
fn a_bar_cut_short_by_a_loop_keeps_its_beats() {
    let four = Meter {
        changes: &[],
        ..meter(0)
    }
    .looped(0, 1920);
    assert_eq!(four.beat_at(960), 2);
    assert_eq!(four.beat_at(1920 + 960), 2, "the next pass");
    assert_eq!(meter(0).beat_at(7680 + 480), 2, "eighths in 7/8");
}

/// What the clock holds: the snapshot playing and the one waiting for its
/// line.
#[derive(Default)]
struct Held(Option<Box<PlaybackSnapshot>>, Option<Box<PlaybackSnapshot>>);

impl Held {
    /// Take what the conductor sent, as the clock does.
    fn receive(&mut self, ports: &mut crate::conductor::ClockPorts) {
        while let Ok(msg) = ports.from_conductor.pop() {
            match msg {
                ClockMsg::Snapshot(snap) if self.0.is_none() => self.0 = Some(snap),
                ClockMsg::Snapshot(snap) => self.1 = Some(snap),
                ClockMsg::BeforeBar { now, on_bar } => *self = Held(Some(now), Some(on_bar)),
                _ => {}
            }
        }
    }
}

#[test]
fn an_edit_heard_at_once_while_a_line_is_prepared_shows_as_it_sounds() {
    // At 8740 in a loop from 0 to 5000, Swing waits for 8840; meanwhile the
    // loop shortens to 0 to 1000, or the meter turns to 1/4, at once.
    for now in [
        json!({"cmd":"set_loop_region","region":{"start":0,"end":1000}}),
        json!({"cmd":"set_meter","num":1,"den":4}),
    ] {
        let session = edits([
            json!({"cmd":"set_loop_region","region":{"start":0,"end":5000}}),
            json!({"cmd":"play"}),
        ]);
        let (handle, mut ports) = held_at(session, 8740.0);
        let swing = json!({"cmd":"set_swing","swing":0.5});
        assert_eq!(landed(&handle, At::NextBar, swing), Some(8840));
        landed(&handle, At::Now, now.clone());
        let mut clock = Held::default();
        clock.receive(&mut ports);
        let (heard, view) = (clock.0.unwrap(), handle.view());
        for tick in [8740, 8800, 8839] {
            let song = heard.song.as_deref();
            assert_eq!(
                (
                    view.timeline_position(tick),
                    view.bars(tick as f64).position(tick)
                ),
                (
                    song.and_then(|s| s.position(tick)),
                    heard.bars().position(tick)
                ),
                "{now} at {tick}"
            );
        }
    }
}

#[test]
fn a_line_a_block_ends_on_keeps_its_tempo_until_it_plays() {
    // A loop of 48 ticks at 120 BPM; 60 BPM is promised for the line at 96.
    let session = edits([
        json!({"cmd":"set_loop_region","region":{"start":0,"end":48}}),
        json!({"cmd":"play"}),
    ]);
    let (handle, mut ports) = held_at(session, 30.0);
    let slower = json!({"cmd":"set_tempo","bpm":60.0});
    assert_eq!(landed(&handle, At::NextBar, slower), Some(96));
    // At 88 another edit waits for that line to pass.
    handle.shared().clock.set(true, 88.0);
    let later = handle.submit(Transaction {
        author: Author::User,
        label: "Swing".into(),
        at: At::NextBar,
        cmds: vec![Command::SetSwing { swing: 0.5 }],
    });
    let mut clock = Held::default();
    clock.receive(&mut ports);
    // A block ends exactly on the line, before its first sample.
    let (mut state, mut out) = (RenderState::default(), Events::with_capacity(64));
    state.play_from(88.0);
    let (cur, next) = (clock.0.as_deref().unwrap(), clock.1.as_deref());
    assert_eq!(
        render_block(cur, next, &mut state, 200, RATE, &mut out),
        None
    );
    assert_eq!(state.tick(), 96.0);
    handle.shared().clock.set(true, 96.0);
    // The conductor may serve the waiting edit before the next block.
    let early = later.recv_timeout(Duration::from_millis(50));
    clock.receive(&mut ports);
    let (cur, next) = (clock.0.as_deref().unwrap(), clock.1.as_deref());
    render_block(cur, next, &mut state, 100, RATE, &mut out);
    assert_eq!(state.tick(), 98.0, "at the promised 60 BPM from 96");
    assert!(early.is_err(), "the next edit waits until 96 has played");
    handle.shared().clock.set(true, 98.0);
    later.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
}
