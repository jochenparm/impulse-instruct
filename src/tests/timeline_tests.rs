use base64::{Engine as _, engine::general_purpose::STANDARD};
use midly::{MetaMessage, MidiMessage, Smf, TrackEventKind};
use serde_json::{Value, json};

use crate::command::{Author, Command, Session, apply};
use crate::midi::file;
use crate::model::{ClipId, LoopRegion, Placement, Project, TrackId};
use crate::sequencer::render::{
    EventKind, Events, RenderState, compile_playback, render_block, samples_between,
};

fn edit(s: Session, value: Value) -> Session {
    apply(s, &serde_json::from_value(value).unwrap(), &Author::User, 0)
        .unwrap()
        .0
}

fn placed() -> Session {
    let mut s = Session::default();
    for cmd in [
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"First","notes":[{"start":0,"len":1000,"pitch":42}]}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"Second","notes":[{"start":0,"len":1000,"pitch":50}]}),
        json!({"cmd":"place_clip","clip":2,"start":500,"len":150}),
        json!({"cmd":"place_clip","clip":1,"start":100,"len":200}),
        json!({"cmd":"add_scene","name":"Turn"}),
        json!({"cmd":"set_scene_clip","scene":3,"track":0,"clip":2}),
    ] {
        s = edit(s, cmd);
    }
    s
}

pub(super) fn rendered(s: &Session, block: u32, total: u32) -> Vec<(u32, EventKind)> {
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(128);
    let mut all = Vec::new();
    let mut at = 0;
    while at < total {
        let n = block.min(total - at);
        render_block(&snap, None, &mut state, n, 1920.0, &mut out);
        all.extend(out.as_slice().iter().map(|e| (at + e.frame, e.kind)));
        at += n;
    }
    assert!(state.playing);
    all
}

#[test]
fn placements_trim_notes_leave_gaps_and_loop_from_a_nonzero_tick_on_the_sample() {
    let mut s = edit(placed(), json!({"cmd":"play"}));
    let on = |pitch| EventKind::NoteOn { pitch, vel: 100 };
    let off = |pitch| EventKind::NoteOff { pitch };
    for block in [64, 127, 256, 1024] {
        assert_eq!(
            rendered(&s, block, 1400),
            [(100, on(42)), (300, off(42)), (500, on(50)), (650, off(50))]
        );
    }
    s = edit(
        s,
        json!({"cmd":"set_loop_region","region":{"start":100,"end":550}}),
    );
    for block in [64, 127, 256, 1024] {
        assert_eq!(
            rendered(&s, block, 1100),
            [
                (100, on(42)),
                (300, off(42)),
                (500, on(50)),
                (550, off(50)),
                (550, on(42)),
                (750, off(42)),
                (950, on(50)),
                (1000, off(50)),
                (1000, on(42))
            ]
        );
    }
}

#[test]
fn placements_carry_their_clip_automation_through_the_loop() {
    let mut s = edit(
        placed(),
        json!({"cmd":"set_automation","clip":1,"target":{"insert":null,"id":7},
               "points":[{"tick":0,"value":0.0},{"tick":50,"value":1.0}]}),
    );
    s = edit(s, json!({"cmd":"play"}));
    s = edit(
        s,
        json!({"cmd":"set_loop_region","region":{"start":100,"end":550}}),
    );
    // One tick per frame: clip 1 plays at 100..300, and at 550..750 after
    // the loop; clip 2 (500..550) has no automation.
    for block in [64, 127, 256, 1024] {
        let params: Vec<(u32, f64)> = rendered(&s, block, 800)
            .into_iter()
            .filter_map(|(at, kind)| match kind {
                EventKind::Param {
                    insert: None,
                    id: 7,
                    value,
                } => Some((at, value)),
                EventKind::Param { .. } => panic!("{kind:?}"),
                _ => None,
            })
            .collect();
        for start in [100, 550] {
            assert!(params.contains(&(start, 0.0)), "block {block}: {params:?}");
            assert!(
                params.contains(&(start + 50, 1.0)),
                "block {block}: {params:?}"
            );
        }
        for (at, value) in params {
            let local = match at {
                100..300 => at - 100,
                550..750 => at - 550,
                _ => panic!("block {block}: automation at {at}"),
            };
            let want = f64::from(local.min(50)) / 50.0;
            assert!(
                (value - want).abs() < 1e-9,
                "block {block}: {value} at {at}"
            );
        }
    }
}

#[test]
fn a_live_scene_takes_over_only_its_lane_and_can_return_to_timeline() {
    let mut s = edit(placed(), json!({"cmd":"play_timeline"}));
    s = apply(
        s,
        &Command::LaunchScene {
            scene: crate::model::SceneId(3),
        },
        &Author::User,
        125,
    )
    .unwrap()
    .0;
    let snap = compile_playback(&s.project, &s.perf, None);
    assert_eq!(snap.tracks[0].clip, ClipId(2));
    assert!(!snap.song.unwrap().lanes.contains_key(&TrackId(0)));
    let restored = edit(s, json!({"cmd":"back_to_timeline","track":0}));
    let snap = compile_playback(&restored.project, &restored.perf, None);
    assert!(snap.tracks.is_empty());
    let song = snap.song.unwrap();
    assert_eq!(
        song.active(&song.lanes[&TrackId(0)], 130).unwrap().0.clip,
        ClipId(1)
    );
}

#[test]
fn append_aligns_to_the_next_bar_and_invalid_placements_leave_the_project_intact() {
    let s = placed();
    let overlap = Command::PlaceClip {
        clip: ClipId(2),
        start: 250,
        len: 100,
        offset: None,
    };
    assert!(apply(s.clone(), &overlap, &Author::User, 0).is_err());
    let overflow = Command::PlaceClip {
        clip: ClipId(2),
        start: u32::MAX,
        len: 1,
        offset: None,
    };
    assert!(apply(s.clone(), &overflow, &Author::User, 0).is_err());
    assert!(
        apply(
            s.clone(),
            &Command::SetLoopRegion {
                region: Some(LoopRegion { start: 10, end: 10 })
            },
            &Author::User,
            0
        )
        .is_err()
    );
    let s = edit(s, json!({"cmd":"append_section","scene":3,"bars":3}));
    assert_eq!(s.project.timeline_end(), 15360);
    assert_eq!(
        s.project.tracks[0].timeline[2],
        Placement {
            clip: ClipId(2),
            start: 3840,
            len: 11520,
            offset: 0
        }
    );
    let locked = edit(
        s.clone(),
        json!({"cmd":"lock","target":{"kind":"clip","id":2}}),
    );
    assert!(
        apply(
            locked,
            &Command::AppendSection {
                scene: crate::model::SceneId(3),
                bars: 1
            },
            &Author::Agent("Jam".into()),
            0
        )
        .is_err()
    );
    let s = edit(s, json!({"cmd":"remove_clip","clip":2}));
    assert_eq!(s.project.tracks[0].timeline.len(), 1);
}

fn fixture() -> Vec<u8> {
    let mut file = b"MThd\0\0\0\x06\0\0\0\x01\0\x60".to_vec();
    let seq = [
        0, 0xff, 3, 4, b'M', b'i', b'x', b'!', 0, 0xff, 1, 2, 0xfe, b'x', 0, 0xff, 0x51, 3, 7,
        0xa1, 0x20, 0, 0xc0, 5, 0, 0x90, 60, 101, 12, 0x92, 64, 80, 12, 0x90, 60, 77, 24, 0x80, 60,
        57, 0, 0xb2, 74, 89, 15, 0x92, 64, 0, 3, 0x80, 60, 33, 6, 0xff, 0x51, 3, 6, 0x8a, 0x1b, 0,
        0xf0, 4, 0x7d, 1, 2, 0xf7, 18, 0xff, 0x2f, 0,
    ];
    crate::midi::smf::append_track(&mut file, &seq);
    file
}

#[test]
fn untouched_midi_is_byte_exact_and_overlapping_pitches_and_channels_are_editable() {
    let bytes = fixture();
    let mut project = Project::default();
    file::import(&mut project, &STANDARD.encode(&bytes)).unwrap();
    assert_eq!(file::export(&project).unwrap(), bytes);
    assert_eq!(project.tracks.len(), 2);
    assert_eq!((project.tracks[0].color, project.tracks[1].color), (0, 1));
    let notes = &project.tracks[0].clips[0].notes;
    assert_eq!(
        notes
            .iter()
            .map(|n| (n.start, n.len, n.vel))
            .collect::<Vec<_>>(),
        [(0, 480, 101), (240, 420, 77)]
    );
    let id = notes[0].id;
    let s = edit(
        Session {
            project,
            ..Default::default()
        },
        json!({"cmd":"move_notes","clip":1,"ids":[id],"ticks":1,"semitones":1}),
    );
    let out = file::export(&s.project).unwrap();
    let smf = Smf::parse(&out).unwrap();
    assert_eq!(smf.header.timing, midly::Timing::Metrical(960.into()));
    let mut tick = 0;
    let events: Vec<_> = smf.tracks[0]
        .iter()
        .map(|e| {
            tick += e.delta.as_int();
            (tick, e.kind)
        })
        .collect();
    let note_on = |ch: u8, p: u8, v: u8| TrackEventKind::Midi {
        channel: ch.into(),
        message: MidiMessage::NoteOn {
            key: p.into(),
            vel: v.into(),
        },
    };
    let off = |p: u8, v: u8| TrackEventKind::Midi {
        channel: 0.into(),
        message: MidiMessage::NoteOff {
            key: p.into(),
            vel: v.into(),
        },
    };
    assert!(events.contains(&(1, note_on(0, 61, 101))) && events.contains(&(481, off(61, 57))));
    assert!(events.contains(&(240, note_on(0, 60, 77))) && events.contains(&(660, off(60, 33))));
    assert!(
        events.contains(&(120, note_on(2, 64, 80))) && events.contains(&(630, note_on(2, 64, 0)))
    );
    assert!(events.contains(&(
        480,
        TrackEventKind::Midi {
            channel: 2.into(),
            message: MidiMessage::Controller {
                controller: 74.into(),
                value: 89.into()
            }
        }
    )));
    assert!(events.contains(&(0, TrackEventKind::Meta(MetaMessage::Text(&[0xfe, b'x'])))));
    assert!(events.contains(&(720, TrackEventKind::SysEx(&[0x7d, 1, 2, 0xf7]))));
    assert!(events.contains(&(720, TrackEventKind::Meta(MetaMessage::Tempo(428571.into())))));
    assert_eq!(
        events.last(),
        Some(&(900, TrackEventKind::Meta(MetaMessage::EndOfTrack)))
    );
}

#[test]
fn native_placements_export_as_trimmed_performance_and_return_at_960_ticks_per_quarter() {
    let s = placed();
    let bytes = file::export(&s.project).unwrap();
    let mut imported = Project::default();
    file::import(&mut imported, &STANDARD.encode(&bytes)).unwrap();
    let notes = &imported.tracks[0].clips[0].notes;
    assert_eq!(
        notes
            .iter()
            .map(|n| (n.start, n.len, n.pitch))
            .collect::<Vec<_>>(),
        [(100, 200, 42), (500, 150, 50)]
    );
    assert_eq!(file::export(&imported).unwrap(), bytes);
}

#[test]
fn smpte_and_nonstandard_metrical_sources_keep_original_times_after_a_rename() {
    for division in [[0xe3, 80], [0x03, 0xe9]] {
        let mut bytes = fixture();
        bytes[12..14].copy_from_slice(&division);
        let mut p = Project::default();
        file::import(&mut p, &STANDARD.encode(&bytes)).unwrap();
        assert_eq!(file::export(&p).unwrap(), bytes);
        let s = edit(
            Session {
                project: p,
                ..Default::default()
            },
            json!({"cmd":"rename_track","track":0,"name":"New name"}),
        );
        let out = file::export(&s.project).unwrap();
        let original = Smf::parse(&bytes).unwrap();
        let rewritten = Smf::parse(&out).unwrap();
        assert_eq!(original.header, rewritten.header);
        let musical = |smf: &Smf<'_>| {
            let mut tick = 0;
            smf.tracks[0]
                .iter()
                .filter_map(|e| {
                    tick += e.delta.as_int();
                    if let TrackEventKind::Midi { channel, message } = e.kind {
                        Some((tick, channel, message))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(musical(&original), musical(&rewritten));
    }
}

#[test]
fn the_song_changes_tempo_where_it_says_on_the_sample() {
    // 120 BPM is one tick a sample at 1920 Hz: half as fast from tick 200,
    // twice as fast from tick 550.
    let mut s = edit(
        placed(),
        json!({"cmd":"set_tempo_change","tick":550,"bpm":240.0}),
    );
    s = edit(s, json!({"cmd":"set_tempo_change","tick":200,"bpm":60.0}));
    let ticks: Vec<u32> = s.project.tempo_changes.iter().map(|c| c.tick).collect();
    assert_eq!(ticks, [200, 550]);
    s = edit(s, json!({"cmd":"play"}));
    let on = |pitch| EventKind::NoteOn { pitch, vel: 100 };
    let off = |pitch| EventKind::NoteOff { pitch };
    for block in [64, 127, 256, 1024] {
        assert_eq!(
            rendered(&s, block, 1400),
            [(100, on(42)), (400, off(42)), (800, on(50)), (950, off(50))],
            "block {block}"
        );
    } // A bounce finds its frames the same way.
    let snap = compile_playback(&s.project, &s.perf, None);
    let between = |from: f64, to: f64| samples_between(&snap, from, to, 1920.0);
    assert_eq!(between(0.0, 500.0), 800.0);
    assert_eq!(between(0.0, 650.0), 950.0);
    assert_eq!(between(300.0, 650.0), 550.0);
    assert_eq!(between(650.0, 300.0), 0.0);
}

#[test]
fn a_looped_song_starts_each_pass_at_its_own_tempo() {
    let mut s = edit(
        placed(),
        json!({"cmd":"set_tempo_change","tick":200,"bpm":60.0}),
    );
    s = edit(
        s,
        json!({"cmd":"set_loop_region","region":{"start":0,"end":600}}),
    );
    s = edit(s, json!({"cmd":"play"}));
    // A pass is 200 samples at 120 BPM and 400 ticks at 60: 1000 samples.
    let snap = compile_playback(&s.project, &s.perf, None);
    let passes = 10000.;
    assert_eq!(
        samples_between(&snap, 150., 600. * passes + 250., 1920.),
        1000. * passes + 150.
    );
    assert_eq!(
        samples_between(&snap, 750., 600. * passes + 250., 1920.),
        1000. * (passes - 1.) + 150.
    );
    let on = |pitch| EventKind::NoteOn { pitch, vel: 100 };
    for block in [64, 333, 1024] {
        let starts: Vec<u32> = rendered(&s, block, 2200)
            .into_iter()
            .filter(|(_, kind)| *kind == on(42))
            .map(|(at, _)| at)
            .collect();
        assert_eq!(starts, [100, 1100, 2100], "block {block}");
    }
}

#[test]
fn tempo_changes_are_set_replaced_and_removed_by_tick() {
    let s = edit(
        placed(),
        json!({"cmd":"set_tempo_change","tick":960,"bpm":90.0}),
    );
    let s = edit(s, json!({"cmd":"set_tempo_change","tick":960,"bpm":100.0}));
    assert_eq!(s.project.tempo_changes.len(), 1);
    assert_eq!(s.project.tempo_changes[0].bpm, 100.0);
    // Agents see them, with the tick that removes or replaces one.
    let summary = crate::command::digest::summarize(&s.project, &s.perf, None);
    assert!(
        summary.contains("Tempo changes in the song: 100 BPM from 1.2.000 (tick 960)."),
        "{summary}"
    );
    for refused in [
        json!({"cmd":"set_tempo_change","tick":0,"bpm":90.0}),
        json!({"cmd":"set_tempo_change","tick":10,"bpm":500.0}),
        json!({"cmd":"set_tempo_change","tick":20,"bpm":null}),
    ] {
        let cmd = serde_json::from_value(refused.clone()).unwrap();
        assert!(
            apply(s.clone(), &cmd, &Author::User, 0).is_err(),
            "{refused}"
        );
    }
    let s = edit(s, json!({"cmd":"set_tempo_change","tick":960,"bpm":null}));
    assert!(s.project.tempo_changes.is_empty());

    // A project file holds them in order and in range.
    let mut project = placed().project;
    project.tempo_changes = vec![
        crate::model::TempoChange {
            tick: 960,
            bpm: 90.0,
            ramp: false,
        },
        crate::model::TempoChange {
            tick: 480,
            bpm: 100.0,
            ramp: false,
        },
    ];
    assert!(crate::command::check::check(&project).is_err());
}

#[test]
fn an_exported_timeline_carries_its_tempo_changes() {
    let s = edit(
        placed(),
        json!({"cmd":"set_tempo_change","tick":480,"bpm":60.0}),
    );
    let bytes = file::export(&s.project).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    let mut tempos = Vec::new();
    for track in &smf.tracks {
        let mut at = 0u32;
        for event in track {
            at += event.delta.as_int();
            if let TrackEventKind::Meta(MetaMessage::Tempo(us)) = event.kind {
                tempos.push((at, us.as_int()));
            }
        }
    }
    let ppq = match smf.header.timing {
        midly::Timing::Metrical(ppq) => u32::from(ppq.as_int()),
        midly::Timing::Timecode(..) => panic!("metrical expected"),
    };
    assert_eq!(tempos, [(0, 500_000), (480 * ppq / 960, 1_000_000)]);
}

#[test]
fn an_imported_file_exports_one_tempo_map_once_the_song_changes_tempo() {
    // Each tempo event's tick, in quarters of 960, and its length of a quarter.
    let tempos = |project: &Project| {
        let bytes = file::export(project).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        let ppq = match smf.header.timing {
            midly::Timing::Metrical(ppq) => u32::from(ppq.as_int()),
            midly::Timing::Timecode(..) => panic!("metrical expected"),
        };
        let mut found = Vec::new();
        for track in &smf.tracks {
            let mut at = 0u32;
            for event in track {
                at += event.delta.as_int();
                if let TrackEventKind::Meta(MetaMessage::Tempo(us)) = event.kind {
                    found.push((at * 960 / ppq, us.as_int()));
                }
            }
        }
        found
    };
    let mut project = Project::default();
    file::import(&mut project, &STANDARD.encode(fixture())).unwrap();
    // The file's own map: 120 BPM, then 140 BPM.
    assert_eq!(tempos(&project).len(), 2);
    let s = edit(
        Session {
            project,
            ..Session::default()
        },
        json!({"cmd":"set_tempo_change","tick":480,"bpm":60.0}),
    );
    assert_eq!(tempos(&s.project), [(0, 500_000), (480, 1_000_000)]);
}

#[test]
fn timeline_automation_owns_the_parameter_in_gaps_and_loops_until_disabled_or_overridden() {
    let mut s = placed();
    for cmd in [
        json!({"cmd":"set_instrument","track":0,"plugin":"synth"}),
        json!({"cmd":"set_automation","clip":1,"target":{"id":7},"points":[{"tick":0,"value":11.}]}),
        json!({"cmd":"set_automation","clip":2,"target":{"id":7},"points":[{"tick":0,"value":12.}]}),
        json!({"cmd":"set_automation","clip":1,"target":{"id":8},"points":[{"tick":0,"value":13.}]}),
        json!({"cmd":"set_timeline_automation","track":0,"target":{"kind":"parameter","id":7},
            "points":[{"tick":100,"value":0.0,"curve":1.0},{"tick":400,"value":100.0}]}),
        json!({"cmd":"set_loop_region","region":{"start":100,"end":550}}),
        json!({"cmd":"play_timeline"}),
    ] {
        s = edit(s, cmd);
    }
    let params = |s: &Session, block, id| {
        rendered(s, block, 700)
            .into_iter()
            .filter_map(|(at, e)| match e {
                EventKind::Param {
                    insert: None,
                    id: p,
                    value,
                } if p == id => Some((at, value)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for block in [50, 127, 1024] {
        let line = params(&s, block, 7);
        for pair in [(0, 0.), (100, 0.), (400, 100.), (500, 100.), (550, 0.)] {
            assert!(line.contains(&pair), "{block}: {line:?}");
        }
        assert!(line.iter().all(|&(at, v)| {
            let tick = if at >= 550 { at - 450 } else { at };
            let t = ((f64::from(tick) - 100.) / 300.).clamp(0., 1.);
            (v - 100. * t * (2. - t)).abs() < 1e-8
        }));
        assert!(params(&s, block, 8).contains(&(100, 13.)));
    }
    let off = edit(
        s.clone(),
        json!({"cmd":"set_timeline_automation","track":0,
        "target":{"kind":"parameter","id":7},"enabled":false}),
    );
    let clips = params(&off, 127, 7);
    assert_eq!(clips.first(), Some(&(100, 11.)));
    assert!(clips.contains(&(500, 12.)));
    let live = edit(s, json!({"cmd":"launch_scene","scene":3}));
    assert_eq!(params(&live, 127, 7)[0], (0, 12.));
    let back = edit(live, json!({"cmd":"back_to_timeline","track":0}));
    assert_eq!(params(&back, 127, 7)[0], (0, 0.));
}
