// ─── tests/project_file_tests.rs ─────────────────────────────────────────────
// A project that comes from a file: the rules it is held to
// (src/command/check.rs).

use serde_json::{Value, json};

use crate::command::check::check;
use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::model::Project;

/// A project with one of everything, made through the commands: track 0
/// with clip 1, bus 2, inserts 3 (track), 4 (bus) and 5 (master), scene 6,
/// route 7 and binding 8.
pub(super) fn full() -> Session {
    let cmds = json!([
        { "cmd": "add_track", "name": "Bass", "role": "bass" },
        { "cmd": "set_instrument", "track": 0, "plugin": "clap:test.synth" },
        { "cmd": "add_clip", "track": 0, "bars": 1, "launch": true, "notes": [
            { "start": 0, "len": 240, "pitch": 36 },
            { "start": 480, "len": 240, "pitch": 43, "prob": 0.5, "ratchet": 2,
              "cond": { "a": 1, "b": 2 } },
        ] },
        { "cmd": "add_bus", "name": "Room" },
        { "cmd": "add_insert", "strip": { "kind": "track", "track": 0 }, "plugin": "clap:fx" },
        { "cmd": "add_insert", "strip": { "kind": "bus", "bus": 2 }, "plugin": "clap:fx" },
        { "cmd": "add_insert", "strip": { "kind": "master" }, "plugin": "clap:fx" },
        { "cmd": "set_send", "track": 0, "bus": 2, "level": 0.5 },
        { "cmd": "set_param", "track": 0, "plugin": "clap:test.synth", "id": 1, "value": 0.1 },
        { "cmd": "set_automation", "clip": 1, "target": { "id": 1 }, "points": [
            { "tick": 0, "value": 0.1 }, { "tick": 960, "value": 0.9 },
        ] },
        { "cmd": "add_scene", "name": "Intro" },
        { "cmd": "set_scene_clip", "scene": 6, "track": 0, "clip": 1 },
        { "cmd": "set_song", "slots": [{ "scene": 6, "bars": 4 }], "looped": true },
        { "cmd": "place_clip", "clip": 1, "start": 0, "len": 3840 },
        { "cmd": "set_loop_region", "region": { "start": 0, "end": 3840 } },
        { "cmd": "set_modulator", "track": 0, "target": { "kind": "cc", "controller": 74 },
          "modulator": { "shape": "sine", "period_ticks": 960, "min": 0.0, "max": 127.0 } },
        { "cmd": "add_route", "from": { "kind": "port", "name": "Keys" },
          "to": { "kind": "track", "track": 0 } },
        { "cmd": "bind", "from": { "kind": "port", "name": "Keys" },
          "when": { "controllers": { "lo": 74, "hi": 74 } }, "track": 0, "target": { "id": 1 } },
        { "cmd": "set_midi_out", "track": 0, "port": "Synth", "channel": 3 },
        { "cmd": "set_owner", "track": 0, "owner": "Bassist" },
        { "cmd": "set_style", "player": "Bassist", "style": "Short notes." },
        { "cmd": "set_brief", "text": "Dub techno." },
        { "cmd": "set_tempo", "bpm": 123.456 },
        { "cmd": "lock", "target": { "kind": "clip", "id": 1 } },
    ]);
    let tx = Transaction {
        author: Author::User,
        label: "one of everything".into(),
        at: At::Now,
        cmds: serde_json::from_value::<Vec<Command>>(cmds).unwrap(),
    };
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

/// What `check` says about the full project with one value replaced.
fn broken(pointer: &str, value: Value) -> String {
    let mut project = serde_json::to_value(full().project).unwrap();
    *project
        .pointer_mut(pointer)
        .unwrap_or_else(|| panic!("no {pointer}")) = value;
    let project: Project = serde_json::from_value(project).unwrap();
    check(&project).expect_err(pointer)
}

#[test]
fn what_the_commands_make_passes_the_check() {
    assert_eq!(check(&Project::default()), Ok(()));
    let project = full().project;
    assert_eq!(check(&project), Ok(()));
    let ids = (
        project.next_id,
        project.scenes[0].id.0,
        project.bindings[0].id.0,
    );
    assert_eq!(ids, (9, 6, 8), "the ids the cases below rely on");
}

fn edit_and_reopen(session: Session, cmds: Vec<Command>) -> Project {
    let tx = Transaction {
        author: Author::User,
        label: "Edit before saving".into(),
        at: At::Now,
        cmds,
    };
    let project = apply_tx(session, &tx, 0).unwrap().session.project;
    let reopened: Project = serde_json::from_slice(&serde_json::to_vec(&project).unwrap()).unwrap();
    check(&reopened).unwrap();
    reopened
}

#[test]
fn a_shortened_clip_reopens_with_its_automation_ramp() {
    let session = full();
    let clip = &session.project.tracks[0].clips[0];
    let lane = clip.automation[0].clone();
    let shorten = Command::SetClipLength {
        clip: clip.id,
        len: 480,
    };
    let reopened = edit_and_reopen(session, vec![shorten]);
    let clip = &reopened.tracks[0].clips[0];
    assert_eq!(clip.len, 480);
    assert_eq!(clip.automation, [lane]);
}

#[test]
fn a_clip_reopens_after_removing_an_automated_insert() {
    let session = full();
    let track = &session.project.tracks[0];
    let insert = track.inserts[0].id;
    let clip = &track.clips[0];
    let mut lane = clip.automation[0].clone();
    lane.target.insert = Some(insert);
    let automate = Command::SetAutomation {
        allow_tail: false,
        clip: clip.id,
        target: lane.target,
        points: lane.points.clone(),
    };
    let reopened = edit_and_reopen(session, vec![automate, Command::RemoveInsert { insert }]);
    assert!(reopened.insert(insert).is_none());
    assert!(reopened.tracks[0].clips[0].automation.contains(&lane));
}

#[test]
fn a_file_that_breaks_a_rule_is_refused_with_the_rule() {
    let clip = "/tracks/0/clips/0";
    let note = |field: &str| format!("{clip}/notes/0/{field}");
    let inserts: Vec<Value> = (20..28)
        .map(|id| json!({ "id": id, "plugin": "clap:fx" }))
        .collect();
    let placed = |clip: u32, start: u32| json!({ "clip": clip, "start": start, "len": 960 });
    let cases: Vec<(String, Value, &str)> = vec![
        // Ids: one counter hands each out once.
        ("/buses/0/id".into(), json!(0), "used twice"),
        ("/scenes/0/id".into(), json!(1), "used twice"),
        ("/next_id".into(), json!(8), "not below the next id"),
        (note("id"), json!(2), "note id 2"),
        (format!("{clip}/next_note"), json!(2), "note id 2"),
        // Room for the counters to count up.
        (
            "/next_id".into(),
            json!(u32::MAX / 2 + 1),
            "next id is above",
        ),
        (
            format!("{clip}/next_note"),
            json!(u32::MAX / 2 + 1),
            "next note id is above",
        ),
        // What playback divides by or indexes.
        (format!("{clip}/len"), json!(0), "it has no length"),
        (note("ratchet"), json!(0), "note 1 is outside"),
        (note("cond"), json!({ "a": 1, "b": 0 }), "note 1 is outside"),
        (note("cond"), json!({ "a": 3, "b": 2 }), "note 1 is outside"),
        (note("pitch"), json!(128), "note 1 is outside"),
        (note("vel"), json!(0), "note 1 is outside"),
        (note("len"), json!(0), "note 1 is outside"),
        (note("start"), json!(3840), "note 1 is outside"),
        (note("prob"), json!(1.5), "note 1 is outside"),
        ("/tempo/bpm".into(), json!(0.0), "tempo 0"),
        ("/tempo/den".into(), json!(3), "4/3 is not a time signature"),
        ("/tempo/num".into(), json!(0), "0/4 is not a time signature"),
        ("/tempo/swing".into(), json!(2.0), "swing 2"),
        (
            "/loop_region".into(),
            json!({ "start": 960, "end": 960 }),
            "loop end",
        ),
        ("/song/slots/0/bars".into(), json!(0), "the song needs"),
        ("/song/slots/0/scene".into(), json!(5), "the song needs"),
        (
            "/modulators/0/modulator/period_ticks".into(),
            json!(0),
            "positive period",
        ),
        // References that lookups follow.
        (
            "/scenes/0/clips/0".into(),
            json!(5),
            "clip 5 is not on track 0",
        ),
        ("/tracks/0/sends/0/bus".into(), json!(5), "sends to bus 5"),
        (
            "/tracks/0/timeline".into(),
            json!([placed(1, 0), placed(1, 480)]),
            "does not fit",
        ),
        (
            "/tracks/0/timeline".into(),
            json!([placed(5, 0)]),
            "does not fit",
        ),
        ("/tracks/0/timeline/0/len".into(), json!(0), "does not fit"),
        (
            format!("{clip}/automation/0/target/insert"),
            json!(4),
            "automates insert 4",
        ),
        (
            format!("{clip}/automation/0/target/insert"),
            json!(9),
            "automates insert 9",
        ),
        (
            format!("{clip}/automation/0/points/1/tick"),
            json!(0),
            "must rise",
        ),
        // Ranges of the mixer and of MIDI.
        (
            "/tracks/0/mix/gain".into(),
            json!(2.5),
            "gain must be in 0..=2",
        ),
        ("/tracks/0/mix/pan".into(), json!(-1.5), "pan -1.5"),
        ("/buses/0/mix/gain".into(), json!(-0.1), "bus 2: a gain"),
        ("/master/gain".into(), json!(9.0), "the master: a gain"),
        (
            "/tracks/0/sends/0/level".into(),
            json!(3.0),
            "gain must be in 0..=2",
        ),
        (
            "/tracks/0/midi_out/channel".into(),
            json!(16),
            "MIDI channel 16",
        ),
        (
            "/routes/0/from/name".into(),
            json!(" "),
            "an endpoint needs a name",
        ),
        (
            "/bindings/0/from".into(),
            json!({ "kind": "track", "track": 0 }),
            "from a port",
        ),
        // Text every agent reads on every turn.
        (
            "/brief".into(),
            json!("x".repeat(2001)),
            "the brief is limited",
        ),
        (
            "/styles/Bassist".into(),
            json!("x".repeat(501)),
            "the style of \"Bassist\"",
        ),
    ];
    for (pointer, value, rule) in cases {
        let why = broken(&pointer, value.clone());
        assert!(why.contains(rule), "{pointer} = {value}: {why}");
    }
    // A higher next id is fine; an eighth insert on a chain is not.
    let mut project = serde_json::to_value(full().project).unwrap();
    project["next_id"] = json!(30);
    let ok: Project = serde_json::from_value(project.clone()).unwrap();
    assert_eq!(check(&ok), Ok(()));
    project["master"]["inserts"] = Value::Array(inserts);
    let crowded: Project = serde_json::from_value(project).unwrap();
    let why = check(&crowded).unwrap_err();
    assert!(why.contains("at most 7 inserts"), "{why}");
}

#[test]
fn an_imported_midi_file_longer_than_any_written_clip_is_held_too() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    // One track at 960 ticks per quarter: a note held for 70 bars of 4/4.
    let track = [
        0x00, 0x90, 0x3C, 0x64, // note on
        0x90, 0xB4, 0x00, 0x80, 0x3C, 0x00, // 268800 ticks later: note off
        0x00, 0xFF, 0x2F, 0x00, // end of track
    ];
    let mut file = b"MThd\0\0\0\x06\0\0\0\x01\x03\xC0MTrk\0\0\0\x0E".to_vec();
    file.extend(track);
    let import = Command::ImportMidi {
        data: STANDARD.encode(file),
    };
    // apply_tx holds every result to `check`.
    let user = |session: Session, cmd: Command| {
        let tx = Transaction {
            author: Author::User,
            label: "long".into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        apply_tx(session, &tx, 0).unwrap().session
    };
    let session = user(Session::default(), import);
    let clip = &session.project.tracks[0].clips[0];
    let late = crate::command::MAX_CLIP_TICKS + 960;
    assert!(clip.len > late, "{}", clip.len);
    // Such a clip is automated along its whole length.
    let ride = json!({ "cmd": "set_automation", "clip": clip.id, "target": { "id": 1 },
                       "points": [{ "tick": late, "value": 0.5 }] });
    user(session, serde_json::from_value(ride).unwrap());
}

// ─── the file itself (src/projects/file.rs) ─────────────────────────────────

use crate::engine::supervisor::{Seed, SlotKey};
use crate::model::{InsertId, TrackId};
use crate::projects::file::{Content, FORMAT, decode, encode, kept, slots, valid_name};

fn states() -> Vec<Seed> {
    let synth = SlotKey::Instrument { track: TrackId(0) };
    let fx = SlotKey::Insert {
        insert: InsertId(5),
    };
    vec![
        (synth, "clap:test.synth".into(), vec![0, 255, 7, 0]),
        (fx, "clap:fx".into(), Vec::new()),
    ]
}

fn content() -> Content {
    let session = full();
    Content::of(&session.project, &session.perf, states())
}

#[test]
fn a_project_file_reads_back_exactly_what_was_saved() {
    let content = content();
    // A file keeps the launched clips but not the revision or the transport.
    assert_eq!(content.project.rev, 0);
    assert_eq!(content.perf.active.len(), 1);
    let bytes = encode(&content, None, false).unwrap();
    let read = decode(&bytes).unwrap();
    assert_eq!(read.content, content);
    assert_eq!((read.name, read.unsaved), (None, false));
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["format"], FORMAT);
    assert_eq!(json["app"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        json["states"][0]["slot"],
        json!({ "kind": "instrument", "track": 0 })
    );
    assert_eq!(json["states"][0]["state"], "AP8HAA==");
    assert!(json.get("name").is_none() && json.get("unsaved").is_none());
    // The autosave also says which project it is and whether it holds more.
    let bytes = encode(&content, Some("My Song"), true).unwrap();
    let read = decode(&bytes).unwrap();
    assert_eq!(
        (read.name.as_deref(), read.unsaved),
        (Some("My Song"), true)
    );
    assert_eq!(read.content, content);
    // An empty project is a file too.
    let empty = Content::default();
    assert_eq!(
        decode(&encode(&empty, None, false).unwrap())
            .unwrap()
            .content,
        empty
    );
}

#[test]
fn a_file_that_is_newer_damaged_or_breaks_a_rule_is_refused_with_the_reason() {
    let good: Value = serde_json::from_slice(&encode(&content(), None, false).unwrap()).unwrap();
    let with = |pointer: &str, value: Value| {
        let mut file = good.clone();
        *file.pointer_mut(pointer).unwrap() = value;
        decode(&serde_json::to_vec(&file).unwrap()).unwrap_err()
    };
    let newer = with("/format", json!(FORMAT + 1));
    assert!(newer.contains("newer Kapellmeister"), "{newer}");
    let state = with("/states/0/state", json!("not base64!"));
    assert!(
        state.contains("the state of clap:test.synth is damaged"),
        "{state}"
    );
    let rule = with("/project/tracks/0/clips/0/len", json!(0));
    assert!(rule.contains("it has no length"), "{rule}");
    for junk in [&b"MThd"[..], b"{}", b"[1, 2]", b""] {
        let why = decode(junk).unwrap_err();
        assert!(why.contains("this is not a project file"), "{why}");
    }
}

#[test]
fn an_autosave_with_a_name_no_file_could_have_is_read_without_it() {
    let mut file: Value =
        serde_json::from_slice(&encode(&content(), Some("Song"), false).unwrap()).unwrap();
    file["name"] = json!("../../etc/passwd");
    file["app"] = json!("99.0.0");
    let read = decode(&serde_json::to_vec(&file).unwrap()).unwrap();
    assert_eq!(read.name, None);
    assert_eq!(read.content, content());
}

#[test]
fn a_projects_name_is_a_plain_file_name() {
    let long = "x".repeat(64);
    for good in [
        "My Song",
        "a",
        "Take 2 (live)",
        "Für Elise",
        "v1.2_final-mix",
        "It's on",
        &long,
    ] {
        assert_eq!(valid_name(good), Ok(()), "{good}");
    }
    let longer = "x".repeat(65);
    for bad in [
        "",
        " ",
        ".",
        "..",
        ".hidden",
        "end.",
        " lead",
        "trail ",
        "a/b",
        "a\\b",
        "../up",
        "~home",
        "nul\0l",
        "line\nbreak",
        "tab\there",
        "star*",
        "what?",
        "a:b",
        "quote\"d",
        &longer,
    ] {
        let why = valid_name(bad).unwrap_err();
        assert!(
            why.contains("a project's name has 1 to 64"),
            "{bad:?}: {why}"
        );
    }
}

#[test]
fn a_state_is_kept_only_for_the_plugin_its_slot_still_names() {
    let project = full().project;
    let named: Vec<(SlotKey, &str)> = slots(&project).into_iter().collect();
    let insert = |id| SlotKey::Insert {
        insert: InsertId(id),
    };
    assert_eq!(
        named,
        [
            (SlotKey::Instrument { track: TrackId(0) }, "clap:test.synth"),
            (insert(3), "clap:fx"),
            (insert(4), "clap:fx"),
            (insert(5), "clap:fx"),
        ]
    );
    let mut all = states();
    all.push((insert(4), "clap:other".into(), vec![1]));
    all.push((insert(9), "clap:fx".into(), vec![2]));
    assert_eq!(kept(&project, &all), states());
}

#[test]
fn every_number_a_project_holds_reads_back_bit_for_bit() {
    // Gains, pans, chances and swing are f32; tempo and parameters f64.
    let mut bits = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..200_000 {
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        let single = f32::from_bits(bits as u32);
        let double = f64::from_bits(bits);
        if single.is_finite() {
            let text = serde_json::to_string(&single).unwrap();
            let back: f32 = serde_json::from_str(&text).unwrap();
            assert_eq!(back.to_bits(), single.to_bits(), "{text}");
        }
        if double.is_finite() {
            let text = serde_json::to_string(&double).unwrap();
            let back: f64 = serde_json::from_str(&text).unwrap();
            assert_eq!(back.to_bits(), double.to_bits(), "{text}");
        }
    }
}

#[test]
fn legacy_tracks_get_free_colors_and_explicit_choices_survive_a_round_trip() {
    let tx = Transaction {
        author: Author::User,
        label: "Four tracks".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Part".into(),
                role: None
            };
            4
        ],
    };
    let session = apply_tx(Session::default(), &tx, 0).unwrap().session;
    let content = Content::of(&session.project, &session.perf, Vec::new());
    let mut file: Value = serde_json::from_slice(&encode(&content, None, false).unwrap()).unwrap();
    let tracks = file["project"]["tracks"].as_array_mut().unwrap();
    tracks[0].as_object_mut().unwrap().remove("color");
    tracks[1].as_object_mut().unwrap().remove("color");
    tracks[2]["color"] = json!(0);
    tracks[3]["color"] = json!(5);
    let restored = decode(&serde_json::to_vec(&file).unwrap()).unwrap().content;
    assert!(
        restored
            .project
            .tracks
            .iter()
            .map(|t| t.color)
            .eq([1, 2, 0, 5])
    );
    assert_eq!(
        decode(&encode(&restored, None, false).unwrap())
            .unwrap()
            .content,
        restored
    );

    file["project"]["tracks"][0]["color"] = json!(255);
    assert!(
        decode(&serde_json::to_vec(&file).unwrap())
            .unwrap_err()
            .contains("colour")
    );
}
