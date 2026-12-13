// ─── tests/recording_tests.rs ────────────────────────────────────────────────
// Where the song is in time (the clock's anchor), and takes: notes played
// at known instants land on the ticks heard then.

use std::time::{Duration, Instant};

use crate::command::{At, Author, Command, MAX_CLIP_TICKS, NoteSpec, Session, Transaction};
use crate::conductor::{Anchor, ClockStatus};
use crate::midi::record::{FinishedPass, Pass, Recording, Take};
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

fn pressure_take(source: &Session) -> FinishedPass {
    let mut session = source.clone();
    session.perf.record = Some(TrackId(0));
    session.perf.playing = true;
    let mut take = Pass::begin(&session).unwrap();
    for (channel, value) in [(0, 12), (1, 120)] {
        take.record(TrackId(0), 0.0, Msg::ChannelPressure { channel, value });
    }
    take.record(
        TrackId(0),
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
    let take = pressure_take(&source.session);
    // This earlier edit consumes the ID observed when the take finished.
    submit(Command::AddClip {
        track: TrackId(0),
        name: Some("Existing".into()),
        bars: None,
        notes: None,
        launch: None,
    });
    handle
        .record_take(source.epoch(), 1, take)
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
    handle.undo().recv_timeout(wait).unwrap().unwrap();
    add("Strings");
    let replacement = handle.view();
    assert_eq!(replacement.session.project.tracks[0].id, TrackId(0));
    let reply = handle.record_take(source.epoch(), 1, pressure_take(&source.session));
    assert!(reply.recv_timeout(wait).unwrap().is_err());
    let after = handle.view();
    assert_eq!(after.session.project.rev, replacement.session.project.rev);
    assert!(after.session.project.tracks[0].clips.is_empty());
}

fn keys(name: &str) -> Command {
    Command::AddTrack {
        name: name.into(),
        role: None,
    }
}

fn attack(key: u8) -> Msg {
    Msg::NoteOn {
        channel: 0,
        key,
        velocity: 100,
    }
}

#[test]
fn one_scene_pass_keeps_leading_silence_and_undo_leaves_the_other_player_alone() {
    use crate::model::{RecordSettings, SceneId};
    let (handle, _ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let submit = |author, cmds| {
        handle
            .submit(Transaction {
                author,
                label: "Edit".into(),
                at: At::Now,
                cmds,
            })
            .recv_timeout(wait)
            .unwrap()
    };
    let scene = SceneId(3);
    let [a, b, c] = [TrackId(0), TrackId(1), TrackId(2)];
    submit(
        Author::User,
        vec![
            keys("Bass"),
            keys("Lead"),
            keys("Keys"),
            Command::AddScene {
                name: "Build".into(),
            },
        ],
    )
    .unwrap();
    let start = Command::RecordScene { scene: Some(scene) };
    assert!(submit(Author::User, vec![start.clone()]).is_err());
    let settings = Command::SetRecordSettings {
        settings: RecordSettings {
            grid: Some(240),
            replace: false,
        },
    };
    submit(
        Author::User,
        vec![
            Command::ArmTrack {
                track: a,
                armed: true,
            },
            Command::ArmTrack {
                track: b,
                armed: true,
            },
            settings.clone(),
        ],
    )
    .unwrap();
    for author in [Author::Mcp, Author::Agent("Producer".into())] {
        assert!(submit(author.clone(), vec![start.clone()]).is_err());
        assert!(submit(author, vec![settings.clone()]).is_err());
    }
    submit(Author::User, vec![start]).unwrap();
    let view = handle.view();
    let mut pass = Pass::begin(&view.session).unwrap();
    for cmd in [
        Command::Stop,
        Command::RecordScene { scene: None },
        Command::LaunchScene { scene },
        Command::RemoveScene { scene },
    ] {
        assert!(submit(Author::Mcp, vec![cmd]).is_err());
    }
    pass.record(a, -0.5, attack(30));
    pass.record(a, 236., attack(36));
    pass.record(b, BAR as f64 + 270., attack(64));
    pass.record(c, 20., attack(80));
    pass.record(
        b,
        4820.,
        Msg::ChannelPressure {
            channel: 0,
            value: 49,
        },
    );
    submit(
        Author::Agent("Producer".into()),
        vec![
            Command::AddClip {
                track: c,
                name: None,
                bars: None,
                notes: None,
                launch: None,
            },
            Command::SetSceneClip {
                scene,
                track: c,
                clip: Some(crate::model::ClipId(4)),
            },
        ],
    )
    .unwrap();
    assert!(
        handle.undo().recv_timeout(wait).unwrap().is_none(),
        "history moved under the active take"
    );
    assert!(pass.active(&handle.view().session));
    let pending = &handle.shared().take_pending;
    pending.store(true, std::sync::atomic::Ordering::Release);
    submit(Author::User, vec![Command::Stop]).unwrap();
    assert!(
        handle.undo().recv_timeout(wait).unwrap().is_none(),
        "Undo removed an unrelated edit before the take arrived"
    );
    let finished = pass.finish(5000., four()).unwrap();
    handle
        .record_take(view.epoch(), 1, finished.clone())
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
    let after = handle.view();
    pending.store(false, std::sync::atomic::Ordering::Release);
    // A delayed duplicate must not fill a slot somebody already took.
    assert!(
        handle
            .record_take(view.epoch(), 2, finished)
            .recv_timeout(wait)
            .unwrap()
            .is_err()
    );
    assert_eq!(handle.view().session.project.rev, after.session.project.rev);
    use crate::projects::{
        file::Content,
        folder::{files, read},
    };
    let content = Content::of(&after.session.project, &after.session.perf, Vec::new());
    let saved = files(&content).unwrap();
    let reopened = read(&saved).unwrap();
    assert_eq!(content, reopened);
    assert!(!reopened.perf.has_armed());
    assert!(reopened.perf.scene_pass.is_none());
    let project = &after.session.project;
    let row = project.scene(scene).unwrap();
    assert_eq!(row.clips.len(), 3);
    for (id, key, start) in [(a, 36, 240), (b, 64, BAR + 240)] {
        let (owner, clip) = project.clip(row.clips[&id]).unwrap();
        assert_eq!(owner.id, id);
        assert_eq!(clip.len, 2 * BAR);
        assert_eq!(clip.notes.len(), 1);
        assert_eq!((clip.notes[0].pitch, clip.notes[0].start), (key, start));
    }
    assert_eq!(
        project.clip(row.clips[&b]).unwrap().1.midi[0].point.tick,
        4820
    );
    assert_eq!(
        handle.undo().recv_timeout(wait).unwrap().as_deref(),
        Some("Record")
    );
    let undone = handle.view();
    assert_eq!(
        undone.session.project.scene(scene).unwrap().clips,
        [(c, crate::model::ClipId(4))].into()
    );
    assert!(undone.session.project.track(a).unwrap().clips.is_empty());
    assert!(undone.session.project.track(b).unwrap().clips.is_empty());
    assert!(undone.session.perf.armed(b));
    assert_eq!(
        handle.redo().recv_timeout(wait).unwrap().as_deref(),
        Some("Record")
    );
    let redone = handle.view();
    assert_eq!(
        Content::of(&redone.session.project, &redone.session.perf, Vec::new()),
        reopened
    );
}

#[test]
fn a_playing_clip_wraps_overdubs_and_replace_clears_its_old_expression() {
    use crate::command::apply;
    use crate::model::{ClipId, RecordSettings, SceneId};
    let track = TrackId(0);
    let clip = ClipId(1);
    let scene = SceneId(2);
    let mut base = Session::default();
    let lane = MidiLane::PitchBend;
    for cmd in [
        keys("Lead"),
        Command::AddClip {
            track,
            name: None,
            bars: None,
            notes: Some(vec![note(0, 120, 60, 90)]),
            launch: None,
        },
        Command::SetMidiLane {
            clip,
            lane,
            points: vec![MidiPoint::new(0, 200, MidiShape::Step)],
            allow_tail: false,
        },
        Command::AddScene {
            name: "Build".into(),
        },
        Command::SetSceneClip {
            scene,
            track,
            clip: Some(clip),
        },
        Command::ArmTrack { track, armed: true },
    ] {
        base = apply(base, &cmd, &Author::User, 0).unwrap().0;
    }
    let record = Command::RecordScene { scene: Some(scene) };
    assert!(apply(base.clone(), &record, &Author::User, 0).is_err());
    for replace in [false, true] {
        let mut s = base.clone();
        let launch = 300;
        let start = launch + u64::from(BAR);
        for (tick, cmd) in [
            (launch, Command::LaunchScene { scene }),
            (
                launch,
                Command::SetRecordSettings {
                    settings: RecordSettings {
                        replace,
                        grid: None,
                    },
                },
            ),
            (start, record.clone()),
        ] {
            s = apply(s, &cmd, &Author::User, tick).unwrap().0;
        }
        let mut pass = Pass::begin(&s).unwrap();
        assert!(
            apply(
                s.clone(),
                &Command::WriteNotes {
                    clip,
                    notes: vec![]
                },
                &Author::Mcp,
                start
            )
            .is_err()
        );
        pass.record(track, start as f64 + 2. * f64::from(BAR) + 30., attack(64));
        let end = start + 2 * u64::from(BAR) + 200;
        let finished = pass.finish(end as f64, four()).unwrap();
        s = apply(s, &Command::RecordScene { scene: None }, &Author::User, end)
            .unwrap()
            .0;
        assert!(s.perf.playing);
        assert!(!s.perf.recording());
        let next = crate::command::apply_tx(s, &finished.into_edit(2, 3).1, end)
            .unwrap()
            .session;
        let (_, part) = next.project.clip(clip).unwrap();
        assert_eq!(part.len, BAR);
        assert_eq!(part.notes.len(), if replace { 1 } else { 2 });
        assert_eq!(part.midi.is_empty(), replace);
        let last = part.notes.last().unwrap();
        assert_eq!((last.pitch, last.start, last.len), (64, 30, 170));
    }
}

#[test]
fn overdub_takes_over_the_audible_song_clip_and_keeps_its_phase() {
    use crate::{
        command::apply,
        model::{ClipId, SceneId, SongSlot},
    };
    let track = TrackId(0);
    let [a, b] = [ClipId(1), ClipId(2)];
    let [intro, verse] = [SceneId(3), SceneId(4)];
    let mut session = Session::default();
    let clip = || Command::AddClip {
        track,
        name: None,
        bars: Some(1),
        notes: None,
        launch: None,
    };
    for cmd in [
        keys("Lead"),
        clip(),
        clip(),
        Command::AddScene {
            name: "Intro".into(),
        },
        Command::AddScene {
            name: "Verse".into(),
        },
        Command::SetSceneClip {
            scene: intro,
            track,
            clip: Some(a),
        },
        Command::SetSceneClip {
            scene: verse,
            track,
            clip: Some(b),
        },
        Command::SetSong {
            slots: vec![
                SongSlot {
                    scene: intro,
                    bars: 1,
                },
                SongSlot {
                    scene: verse,
                    bars: 1,
                },
            ],
            looped: true,
        },
        Command::LaunchClip { clip: a },
        Command::PlaySong,
        Command::ArmTrack { track, armed: true },
    ] {
        session = apply(session, &cmd, &Author::User, 0).unwrap().0;
    }
    let record = |scene| Command::RecordScene { scene: Some(scene) };
    let launch = u64::from(BAR) * 3;
    let now = launch + 90;
    assert!(
        apply(session.clone(), &record(intro), &Author::User, now).is_err(),
        "the old live clip is no longer playing"
    );
    let session = apply(session, &record(verse), &Author::User, now)
        .unwrap()
        .0;
    let active = session.perf.active[&track];
    assert_eq!((active.clip, active.launch), (b, launch));
    assert!(
        session
            .perf
            .song
            .as_ref()
            .unwrap()
            .overrides
            .contains(&track)
    );
    let mut pass = Pass::begin(&session).unwrap();
    pass.record(track, now as f64, attack(67));
    let finished = pass.finish(now as f64 + 80., four()).unwrap();
    let (destination, tx) = finished.into_edit(1, session.project.next_id);
    assert!(destination.matches(&session.project));
    assert!(
        matches!(&tx.cmds[..], [Command::AddNotes {clip, notes}] if *clip == b && notes[0].start == 90)
    );
}

#[test]
fn overdubbing_a_trimmed_placement_keeps_the_offset_in_the_recorded_notes() {
    use crate::{
        command::apply,
        model::{ClipId, SceneId},
    };
    let track = TrackId(0);
    let clip = ClipId(1);
    let scene = SceneId(2);
    let mut session = Session::default();
    for cmd in [
        keys("Keys"),
        Command::AddClip {
            track,
            name: None,
            bars: Some(1),
            notes: None,
            launch: None,
        },
        Command::AddScene {
            name: "Intro".into(),
        },
        Command::SetSceneClip {
            scene,
            track,
            clip: Some(clip),
        },
        Command::PlaceClip {
            clip,
            start: 960,
            len: 1920,
            offset: Some(240),
        },
        Command::PlayTimeline,
        Command::ArmTrack { track, armed: true },
    ] {
        session = apply(session, &cmd, &Author::User, 0).unwrap().0;
    }
    let session = apply(
        session,
        &Command::RecordScene { scene: Some(scene) },
        &Author::User,
        1080,
    )
    .unwrap()
    .0;
    assert_eq!(session.perf.active[&track].launch, 720);
    let mut pass = Pass::begin(&session).unwrap();
    pass.record(track, 1080., attack(67));
    let finished = pass.finish(1200., four()).unwrap();
    let (_, tx) = finished.into_edit(1, session.project.next_id);
    assert!(
        matches!(&tx.cmds[..], [Command::AddNotes {clip: c,notes}] if *c==clip && notes[0].start==360)
    );
}
