// ─── tests/project_folder_tests.rs ──────────────────────────────────────────
// Project folder layout (src/projects/folder.rs): round-trip, stable diffs on
// renames and single-record edits, the project's own order of tracks and
// clips, and `command::check` enforcement on read.

use serde_json::{Value, json};

use super::project_file_tests::full;
use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::engine::supervisor::{Seed, SlotKey};
use crate::model::{InsertId, ParamTarget, TrackId};
use crate::projects::file::Content;
use crate::projects::folder::{FORMAT, Files, files, in_order, is_local, read, state_path};

fn states() -> Vec<Seed> {
    vec![
        (
            SlotKey::Instrument { track: TrackId(0) },
            "clap:test.synth".into(),
            vec![0, 255, 7, 0],
        ),
        (
            SlotKey::Insert {
                insert: InsertId(5),
            },
            "clap:fx".into(),
            Vec::new(),
        ),
    ]
}

fn content() -> Content {
    let session = full();
    Content::of(&session.project, &session.perf, states())
}

#[test]
fn folder_history_distinguishes_a_reinstalled_instrument_from_the_same_install() {
    use std::sync::Arc;
    let mut original = content();
    let legacy = files(&original).unwrap();
    let track = TrackId(0);
    let installed = Arc::make_mut(&mut original.project.tracks[0])
        .instrument
        .as_mut()
        .unwrap();
    installed.installed_at = Some(8);
    let restored = read(&files(&original).unwrap()).unwrap();
    let instrument = original.project.instrument(track).unwrap();
    let mut loaded = restored.project.instrument(track).unwrap().clone();
    assert!(loaded.same_install(instrument));
    assert_ne!(loaded.instance(), instrument.instance());
    loaded.retain_instance(instrument);
    assert_eq!(loaded.instance(), instrument.instance());
    loaded.installed_at = Some(10);
    assert!(!loaded.same_install(instrument));
    let old = read(&legacy).unwrap();
    let unidentified = old.project.instrument(track).unwrap();
    assert!(!unidentified.same_install(instrument));
    assert!(!unidentified.same_install(unidentified));
    assert_eq!(files(&old).unwrap(), legacy);
}

#[test]
fn a_project_folder_reads_back_exactly_what_was_written() {
    let content = content();
    let map = files(&content).unwrap();
    assert_eq!(read(&map).unwrap(), content);
    let meta: Value = serde_json::from_slice(&map["kapellmeister.json"]).unwrap();
    assert_eq!(meta["format"], 2);
    assert!(map.contains_key("project.json"));
    assert!(map.contains_key("scenes.json"));
    assert_eq!(map["brief.md"], b"Dub techno.");
    assert!(map.contains_key("tracks/0/track.json"));
    assert!(map.contains_key("tracks/0/clips/1.clip"));
    assert_eq!(map["states/instrument-0.state"], vec![0, 255, 7, 0]);
    assert!(map["states/insert-5.state"].is_empty());
    assert!(map.contains_key("local/performance.json"));
    assert!(is_local("local/performance.json"));
    assert!(!is_local("project.json"));

    let empty = Content::default();
    let empty_map = files(&empty).unwrap();
    assert!(!empty_map.contains_key("brief.md"));
    assert!(!empty_map.contains_key("local/performance.json"));
    assert_eq!(read(&empty_map).unwrap(), empty);
}

#[test]
fn one_note_per_line_and_renames_touch_only_their_own_file() {
    let session = full();
    let initial = files(&Content::of(&session.project, &session.perf, states())).unwrap();
    let clip_text = std::str::from_utf8(&initial["tracks/0/clips/1.clip"]).unwrap();
    // Two notes -> two distinct single-line note records inside `"notes"`.
    let note_lines = clip_text
        .lines()
        .filter(|l| l.trim_start().starts_with("{\"id\":"))
        .count();
    assert_eq!(note_lines, 2, "{clip_text}");

    // Renaming a track or clip keeps all file paths identical and changes only one file.
    let rename = Transaction {
        author: Author::User,
        label: "rename".into(),
        at: At::Now,
        cmds: vec![Command::RenameTrack {
            track: TrackId(0),
            name: "Sub Bass".into(),
        }],
    };
    let renamed_session = apply_tx(session.clone(), &rename, 0).unwrap().session;
    let renamed = files(&Content::of(
        &renamed_session.project,
        &renamed_session.perf,
        states(),
    ))
    .unwrap();
    let changed_keys: Vec<_> = renamed
        .iter()
        .filter(|(k, v)| initial.get(*k) != Some(*v))
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        initial.keys().collect::<Vec<_>>(),
        renamed.keys().collect::<Vec<_>>()
    );
    assert_eq!(changed_keys, ["tracks/0/track.json"]);

    // Editing an automation point leaves everything else byte-identical.
    let auto = Transaction {
        author: Author::User,
        label: "auto".into(),
        at: At::Now,
        cmds: vec![Command::SetAutomation {
            allow_tail: false,
            clip: crate::model::ClipId(1),
            target: ParamTarget {
                insert: None,
                id: 1,
            },
            points: serde_json::from_value(json!([
                { "tick": 0, "value": 0.1 },
                { "tick": 960, "value": 0.42 }
            ]))
            .unwrap(),
        }],
    };
    let auto_session = apply_tx(session, &auto, 0).unwrap().session;
    let after_auto = files(&Content::of(
        &auto_session.project,
        &auto_session.perf,
        states(),
    ))
    .unwrap();
    let changed_auto: Vec<_> = after_auto
        .iter()
        .filter(|(k, v)| initial.get(*k) != Some(*v))
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(changed_auto, ["tracks/0/clips/1.clip"]);
}

#[test]
fn a_folder_that_is_newer_mismatched_or_breaks_a_rule_is_refused() {
    let base = files(&content()).unwrap();

    let mut newer = base.clone();
    newer.insert(
        "kapellmeister.json".into(),
        format!("{{\"format\":{},\"app\":\"99.0\"}}\n", FORMAT + 1).into_bytes(),
    );
    assert!(read(&newer).unwrap_err().contains("newer Kapellmeister"));

    let mut missing_meta = base.clone();
    missing_meta.remove("kapellmeister.json");
    assert!(
        read(&missing_meta)
            .unwrap_err()
            .contains("missing kapellmeister.json")
    );

    let mut id_mismatch = base.clone();
    let wrong_track = std::str::from_utf8(&base["tracks/0/track.json"])
        .unwrap()
        .replace("\"id\": 0", "\"id\": 9");
    id_mismatch.insert("tracks/0/track.json".into(), wrong_track.into_bytes());
    assert!(read(&id_mismatch).unwrap_err().contains("holds track 9"));

    let mut broken_rule = base.clone();
    let bad_clip = std::str::from_utf8(&base["tracks/0/clips/1.clip"])
        .unwrap()
        .replace("\"len\": 3840", "\"len\": 0");
    broken_rule.insert("tracks/0/clips/1.clip".into(), bad_clip.into_bytes());
    assert!(read(&broken_rule).unwrap_err().contains("it has no length"));

    let mut orphan_clip = Files::from_iter(base);
    orphan_clip.remove("tracks/0/track.json");
    assert!(read(&orphan_clip).unwrap_err().contains("missing track 0"));
}

#[test]
fn state_paths_match_slot_keys_and_fuzz_round_trips() {
    assert_eq!(
        state_path(SlotKey::Instrument { track: TrackId(3) }),
        "states/instrument-3.state"
    );
    assert_eq!(
        state_path(SlotKey::Insert {
            insert: InsertId(12)
        }),
        "states/insert-12.state"
    );

    // Build a varied session through several commands and verify exact round-trip.
    let cmds = json!([
        { "cmd": "add_track", "name": "Drums", "role": "drums" },
        { "cmd": "set_drum_map", "track": 0, "drums": [
            { "pitch": 36, "name": "Kick" },
            { "pitch": 38, "name": "Snare" }
        ] },
        { "cmd": "add_clip", "track": 0, "bars": 2, "notes": [
            { "start": 0, "len": 240, "pitch": 36, "vel": 120 },
            { "start": 480, "len": 240, "pitch": 38, "vel": 95, "ratchet": 3 }
        ] },
        { "cmd": "set_tempo_change", "tick": 1920, "bpm": 135.5 },
        { "cmd": "set_swing", "swing": 0.35 },
        { "cmd": "set_meter", "num": 7, "den": 8 }
    ]);
    let tx = Transaction {
        author: Author::Agent("Producer".into()),
        label: "groove".into(),
        at: At::Now,
        cmds: serde_json::from_value(cmds).unwrap(),
    };
    let session = apply_tx(Session::default(), &tx, 0).unwrap().session;
    let c = Content::of(&session.project, &session.perf, Vec::new());
    assert_eq!(read(&files(&c).unwrap()).unwrap(), c);
}

#[test]
fn random_edits_round_trip_through_the_folder_layout() {
    let mut rng = 0x1234_5678_9ABC_DEF0u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut session = full();
    for step in 0..120u32 {
        let track = session.project.tracks[0].id;
        let clip = session.project.tracks[0].clips[0].id;
        let cmd = match step % 7 {
            0 => Command::SetMix {
                track,
                gain: Some(((next() % 10) as f32) / 5.0),
                pan: Some(((next() % 10) as f32) / 5.0 - 1.0),
                mute: None,
                solo: None,
            },
            1 => Command::AddNotes {
                clip,
                notes: vec![crate::command::NoteSpec {
                    start: ((next() % 16) as u32) * 240,
                    len: 240,
                    pitch: 36 + (next() % 48) as u8,
                    vel: Some(1 + (next() % 127) as u8),
                    prob: Some(0.75),
                    ratchet: Some(1 + (next() % 4) as u8),
                    cond: None,
                }],
            },
            2 => Command::SetParam {
                track,
                plugin: "clap:test.synth".into(),
                id: 1,
                value: ((next() % 100) as f64) / 100.0,
            },
            3 => Command::SetTempo {
                bpm: 80.0 + (next() % 80) as f64,
            },
            4 => Command::SetBrief {
                text: format!("Step {step} brief"),
            },
            5 => Command::SetTrackColor {
                track,
                color: (next() % u64::from(crate::model::TRACK_COLORS)) as u8,
            },
            _ => Command::RenameClip {
                clip,
                name: format!("Clip {step}"),
            },
        };
        let tx = Transaction {
            author: Author::User,
            label: format!("step {step}"),
            at: At::Now,
            cmds: vec![cmd],
        };
        session = apply_tx(session, &tx, 0).unwrap().session;
        let c = Content::of(&session.project, &session.perf, states());
        let map = files(&c).unwrap();
        assert_eq!(read(&map).unwrap(), c, "step {step}");
    }
}

#[test]
fn legacy_tracks_get_free_colors_and_explicit_choices_survive_a_folder_round_trip() {
    let tx = Transaction {
        author: Author::User,
        label: "Four tracks".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Part".into(),
                role: None,
            };
            4
        ],
    };
    let session = apply_tx(Session::default(), &tx, 0).unwrap().session;
    let content = Content::of(&session.project, &session.perf, Vec::new());
    let mut map = files(&content).unwrap();

    for (tid, replacement) in [(0, None), (1, None), (2, Some(0)), (3, Some(5))] {
        let path = format!("tracks/{tid}/track.json");
        let mut doc: Value = serde_json::from_slice(&map[&path]).unwrap();
        match replacement {
            Some(c) => doc["color"] = json!(c),
            None => {
                doc.as_object_mut().unwrap().remove("color");
            }
        }
        map.insert(path, serde_json::to_vec(&doc).unwrap());
    }

    let restored = read(&map).unwrap();
    assert!(
        restored
            .project
            .tracks
            .iter()
            .map(|t| t.color)
            .eq([1, 2, 0, 5])
    );
    assert_eq!(read(&files(&restored).unwrap()).unwrap(), restored);

    let mut invalid = map;
    let mut bad: Value = serde_json::from_slice(&invalid["tracks/0/track.json"]).unwrap();
    bad["color"] = json!(255);
    invalid.insert(
        "tracks/0/track.json".into(),
        serde_json::to_vec(&bad).unwrap(),
    );
    assert!(read(&invalid).unwrap_err().contains("colour"));
}

#[test]
fn listed_items_come_in_their_order_each_exactly_once() {
    let items = || std::collections::BTreeMap::from([(1u32, "a"), (2, "b"), (3, "c")]);
    assert_eq!(in_order(&[3, 1, 2], items(), "x").unwrap(), ["c", "a", "b"]);
    assert!(
        in_order(&[3, 1], items(), "x")
            .unwrap_err()
            .contains("2 is not listed in x")
    );
    assert!(
        in_order(&[3, 1, 1, 2], items(), "x")
            .unwrap_err()
            .contains("lists 1 twice")
    );
    assert!(in_order(&[3, 1, 2, 4], items(), "x").is_err());
}

#[test]
fn tracks_and_clips_keep_their_order_through_the_folder() {
    let add = |name: &str| Command::AddTrack {
        name: name.into(),
        role: None,
    };
    let clip = |track: u32, name: &str| Command::AddClip {
        track: TrackId(track),
        name: Some(name.into()),
        bars: Some(1),
        notes: None,
        launch: None,
    };
    let tx = Transaction {
        author: Author::User,
        label: "Parts".into(),
        at: At::Now,
        cmds: vec![
            add("A"),
            add("B"),
            add("C"),
            clip(1, "one"),
            clip(1, "two"),
            clip(1, "three"),
        ],
    };
    let mut session = apply_tx(Session::default(), &tx, 0).unwrap().session;
    // An order other than the ids': nothing requires theirs.
    let tracks = &mut session.project.tracks;
    tracks.rotate_left(1);
    let b = std::sync::Arc::make_mut(&mut tracks[0]);
    b.clips.reverse();
    b.clips.swap(0, 1);
    crate::command::check::check(&session.project).unwrap();
    let content = Content::of(&session.project, &session.perf, Vec::new());
    let map = files(&content).unwrap();
    let back = read(&map).unwrap();
    assert_eq!(back, content);
    let names: Vec<&str> = back
        .project
        .tracks
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(names, ["B", "C", "A"]);
    let clips: Vec<&str> = back.project.tracks[0]
        .clips
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(clips, ["two", "three", "one"]);

    // A track's folder the order does not list is refused, not guessed at.
    let mut extra = map.clone();
    extra.insert(
        "tracks/9/track.json".into(),
        map["tracks/0/track.json"].clone(),
    );
    let mut doc: Value = serde_json::from_slice(&extra["tracks/9/track.json"]).unwrap();
    doc["id"] = json!(9);
    extra.insert(
        "tracks/9/track.json".into(),
        serde_json::to_vec(&doc).unwrap(),
    );
    assert!(
        read(&extra)
            .unwrap_err()
            .contains("not listed in project.json")
    );
}

#[test]
fn a_project_file_without_tempo_master_song_or_order_is_refused() {
    let base = files(&content()).unwrap();
    for field in ["tempo", "master", "song", "tracks", "next_id"] {
        let mut doc: Value = serde_json::from_slice(&base["project.json"]).unwrap();
        doc.as_object_mut().unwrap().remove(field);
        let mut map = base.clone();
        map.insert("project.json".into(), serde_json::to_vec(&doc).unwrap());
        let why = read(&map).unwrap_err();
        assert!(why.contains(&format!("missing field `{field}`")), "{why}");
    }
    let mut doc: Value = serde_json::from_slice(&base["tracks/0/track.json"]).unwrap();
    doc.as_object_mut().unwrap().remove("clips");
    let mut map = base;
    map.insert(
        "tracks/0/track.json".into(),
        serde_json::to_vec(&doc).unwrap(),
    );
    assert!(read(&map).unwrap_err().contains("missing field `clips`"));
}

#[test]
fn files_with_two_spellings_of_one_project_id_are_refused() {
    let original = files(&content()).unwrap();
    for (real, alias) in [
        ("tracks/0/track.json", "tracks/00/track.json"),
        ("tracks/0/clips/1.clip", "tracks/0/clips/01.clip"),
        ("states/instrument-0.state", "states/instrument-00.state"),
    ] {
        let mut map = original.clone();
        map.insert(alias.into(), original[real].clone());
        assert!(read(&map).is_err(), "accepted {alias} alongside {real}");
    }
}

#[test]
fn a_folder_with_a_nameless_or_unordered_marker_is_refused() {
    let tx = Transaction {
        author: Author::User,
        label: "markers".into(),
        at: At::Now,
        cmds: [(1920, "A"), (3840, "B"), (9600, "C")]
            .map(|(tick, name)| Command::AddMarker {
                tick,
                name: name.into(),
            })
            .into(),
    };
    let s = apply_tx(super::project_file_tests::full(), &tx, 0)
        .unwrap()
        .session;
    let base = files(&Content::of(&s.project, &s.perf, Vec::new())).unwrap();
    assert!(read(&base).is_ok(), "the folder as written reads");
    let edited = |edit: &dyn Fn(&mut Vec<Value>)| {
        let mut doc: Value = serde_json::from_slice(&base["project.json"]).unwrap();
        edit(doc["markers"].as_array_mut().unwrap());
        let mut map = base.clone();
        map.insert("project.json".into(), serde_json::to_vec(&doc).unwrap());
        read(&map).unwrap_err()
    };
    let b = s.project.markers[1].id;
    assert_eq!(
        edited(&|m| m[1]["name"] = json!(" \t")),
        format!("{b} needs a name")
    );
    let why = edited(&|m| m.reverse());
    assert!(
        why.starts_with("markers come in order of their ticks")
            && why.contains(&format!("{b} at tick 3840")),
        "{why}"
    );
    let why = edited(&|m| {
        let id = m[0]["id"].clone();
        m[2]["id"] = id;
    });
    assert!(why.contains("used twice"), "{why}");
}

#[test]
fn track_automation_round_trips_separately_from_clip_automation() {
    let tx = Transaction {
        author: Author::User, at: At::Now, label: "Ride".into(),
        cmds: serde_json::from_value(json!([{
            "cmd":"set_timeline_automation", "track":0, "target":{"kind":"volume"},
            "mode":"latch", "points":[{"tick":960,"value":0.2,"curve":-0.8},{"tick":1920,"value":1.0}]
        }])).unwrap(),
    };
    let s = apply_tx(full(), &tx, 0).unwrap().session;
    let written = Content::of(&s.project, &s.perf, states());
    let mut map = files(&written).unwrap();
    let loaded = read(&map).unwrap();
    assert_eq!(loaded, written);
    assert_eq!(files(&loaded).unwrap(), map);
    let path = "tracks/0/track.json";
    let mut bad: Value = serde_json::from_slice(&map[path]).unwrap();
    bad["automation_lanes"][0]["points"][0]["curve"] = json!(2.0);
    map.insert(path.into(), serde_json::to_vec(&bad).unwrap());
    assert!(read(&map).unwrap_err().contains("curve"));
}

pub(super) fn with_audio(audio: crate::model::AudioClip) -> Content {
    use crate::model::{Clip, ClipId, Track, TrackKind};
    use std::sync::Arc;
    let mut content = Content::default();
    let mut track = Track::new(TrackId(0), "Bass".into(), Default::default());
    track.kind = TrackKind::Audio;
    track.clips.push(Arc::new(Clip {
        id: ClipId(1),
        allocation: Arc::default(),
        name: "Riff".into(),
        len: 20,
        notes: Arc::default(),
        next_note: 1,
        automation: vec![],
        midi: Arc::default(),
        comp: None,
        audio: Some(Arc::new(audio)),
    }));
    content.project.tracks.push(Arc::new(track));
    content.project.next_id = 2;
    content
}

#[test]
fn audio_folders_keep_source_frames_and_never_serialize_the_pcm() {
    use crate::model::{
        AudioClip,
        audio::{MediaRef, Pcm},
    };
    use std::sync::Arc;
    let mut audio = AudioClip::new(MediaRef {
        sha256: "ab".repeat(32),
        ext: "flac".into(),
        frames: 441,
        sample_rate: 44100,
        channels: 1,
        pcm: Some(Arc::new(Pcm::new(48000, vec![[0.25; 2]; 480]))),
    });
    assert_eq!(audio.media.at_rate(audio.end, 48000), 480);
    audio.start = 28;
    audio.reverse = true;
    audio.fade_in.ticks = 3;
    let content = with_audio(audio);
    let map = files(&content).unwrap();
    let manifest: Value = serde_json::from_slice(&map["kapellmeister.json"]).unwrap();
    assert_eq!(manifest["format"], FORMAT);
    let path = "tracks/0/clips/1.clip";
    let clip: Value = serde_json::from_slice(&map[path]).unwrap();
    assert!(clip["audio"]["media"].get("pcm").is_none());
    assert!(!map.keys().any(|path| path.starts_with("media/")));
    let loaded = read(&map).unwrap();
    assert_eq!(loaded, content);
    assert!(
        loaded.project.tracks[0].clips[0]
            .audio
            .as_ref()
            .unwrap()
            .media
            .pcm()
            .is_none()
    );

    for (field, invalid) in [
        ("/audio/media/sha256", json!("../bad")),
        ("/audio/media/ext", json!("../../wav")),
        ("/audio/media/sample_rate", json!(0)),
        ("/audio/end", json!(442)),
        ("/audio/start", json!(441)),
        ("/audio/fade_in/ticks", json!(21)),
        ("/audio/fade_out/curve", json!(2)),
        ("/audio", Value::Null),
    ] {
        let mut bad = map.clone();
        let mut changed = clip.clone();
        *changed.pointer_mut(field).unwrap() = invalid;
        bad.insert(path.into(), serde_json::to_vec(&changed).unwrap());
        assert!(read(&bad).is_err(), "{field}");
    }
}
