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
        // What playback divides by or indexes.
        (format!("{clip}/len"), json!(0), "its length 0"),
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
        (
            format!("{clip}/automation/0/points/1/tick"),
            json!(crate::command::MAX_CLIP_TICKS),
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
