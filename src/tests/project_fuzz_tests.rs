// ─── tests/project_fuzz_tests.rs ────────────────────────────────────────────
// Whatever the commands make of a project, a file must be able to hold it:
// random commands, and after each the project passes `check` (apply_tx holds
// it to that in tests) and reads back from a file as it is.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::model::Project;
use crate::projects::file::{Content, decode, encode};

/// Small and repeatable: xorshift.
struct Rng(u64);

impl Rng {
    fn next(&mut self, below: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(below.max(1))) as u32
    }

    /// One of `ids`, or now and then an id that is not there.
    fn pick(&mut self, ids: &[u32]) -> u32 {
        if ids.is_empty() || self.next(12) == 0 {
            return self.next(40);
        }
        ids[self.next(ids.len() as u32) as usize]
    }

    fn of<'a>(&mut self, values: &'a [Value]) -> &'a Value {
        &values[self.next(values.len() as u32) as usize]
    }
}

fn notes(rng: &mut Rng) -> Value {
    let note = |rng: &mut Rng| {
        json!({
            "start": rng.next(16) * 240, "len": 120 + rng.next(4) * 240, "pitch": 30 + rng.next(60),
            "vel": 1 + rng.next(127), "prob": f64::from(rng.next(5)) / 4.0,
            "ratchet": 1 + rng.next(8), "cond": { "a": 1, "b": 1 + rng.next(4) },
        })
    };
    Value::Array((0..rng.next(5)).map(|_| note(rng)).collect())
}

/// A Standard MIDI File, base64: one track, one note a quarter long.
fn midi_file() -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut file = b"MThd\0\0\0\x06\0\0\0\x01\x03\xC0MTrk\0\0\0\x0D".to_vec();
    // Note on, 960 ticks later note off, end of track.
    file.extend([0x00, 0x90, 0x3C, 0x64, 0x87, 0x40, 0x80, 0x3C, 0x00]);
    file.extend([0x00, 0xFF, 0x2F, 0x00]);
    STANDARD.encode(file)
}

/// A command that mostly fits `project`.
fn command(rng: &mut Rng, project: &Project) -> Value {
    let tracks: Vec<u32> = project.tracks.iter().map(|t| t.id.0).collect();
    let clips: Vec<u32> = project
        .tracks
        .iter()
        .flat_map(|t| t.clips.iter().map(|c| c.id.0))
        .collect();
    let buses: Vec<u32> = project.buses.iter().map(|b| b.id.0).collect();
    let scenes: Vec<u32> = project.scenes.iter().map(|s| s.id.0).collect();
    let routes: Vec<u32> = project.routes.iter().map(|r| r.id.0).collect();
    let bindings: Vec<u32> = project.bindings.iter().map(|b| b.id.0).collect();
    let markers: Vec<u32> = project.markers.iter().map(|m| m.id.0).collect();
    let inserts: Vec<u32> = crate::projects::file::slots(project)
        .into_keys()
        .filter_map(|slot| match slot {
            crate::engine::supervisor::SlotKey::Insert { insert } => Some(insert.0),
            _ => None,
        })
        .collect();
    let (track, clip) = (rng.pick(&tracks), rng.pick(&clips));
    let (bus, scene, insert) = (rng.pick(&buses), rng.pick(&scenes), rng.pick(&inserts));
    let (route, binding) = (rng.pick(&routes), rng.pick(&bindings));
    let strip = [
        json!({ "kind": "track", "track": track }),
        json!({ "kind": "bus", "bus": bus }),
        json!({ "kind": "master" }),
    ];
    let target = [json!({ "id": 1 }), json!({ "insert": insert, "id": 2 })];
    let mod_target = [
        json!({ "kind": "cc", "controller": 74 }),
        json!({ "kind": "param", "id": 3 }),
        json!({ "kind": "param", "insert": insert, "id": 3 }),
    ];
    let points: Vec<Value> = (0..rng.next(4))
        .map(|_| json!({ "tick": rng.next(8) * 480, "value": 0.25 }))
        .collect();
    let port = json!({ "kind": "port", "name": "Keys" });
    let lock = [
        json!({ "kind": "track", "id": track }),
        json!({ "kind": "clip", "id": clip }),
        json!({ "kind": "param", "id": { "track": track, "id": 1 } }),
    ];
    let lengths = [120, 480, 960, 3840, 7680];
    let len = lengths[rng.next(5) as usize];
    let maybe = |rng: &mut Rng, value: Value| {
        if rng.next(2) == 0 { value } else { Value::Null }
    };
    let plugin = [json!("clap:synth"), json!("clap:other"), Value::Null];
    let den = [2, 4, 8][rng.next(3) as usize];
    let locking = ["lock", "unlock"][rng.next(2) as usize];
    // Every shape; an empty step list or a level outside 0..=1 now and then is refused.
    let shapes = [
        "sine", "triangle", "square", "saw", "random", "step", "envelope",
    ];
    let shape = shapes[rng.next(7) as usize];
    let levels = [json!([0.0, 0.5, 1.0]), json!([]), json!([0.25, 1.5])];
    let mut modulator = json!({ "shape": shape, "period_ticks": 960, "min": 0.0, "max": 1.0 });
    match shape {
        "random" => modulator["seed"] = json!(rng.next(100)),
        "step" => modulator["steps"] = rng.of(&levels).clone(),
        "envelope" => {
            modulator["envelope"] = json!({ "attack_ticks": rng.next(480), "decay_ticks": rng.next(480),
                "sustain": f64::from(rng.next(6)) / 4.0 - 0.25, "release_ticks": rng.next(480) });
        }
        _ => {}
    }
    // A gain in 0..=2 and a pan in -1..=1.
    let (gain, pan) = (
        f64::from(rng.next(5)) / 2.0,
        f64::from(rng.next(5)) / 2.0 - 1.0,
    );
    let (on, channel) = (rng.next(2) == 0, rng.next(17));
    // Up to three names, a pitch now and then twice; none removes the map.
    let drums: Vec<Value> = (0..rng.next(4))
        .map(|_| json!({ "pitch": 35 + rng.next(4), "name": "Hit" }))
        .collect();
    let (change_at, bpm) = (1 + rng.next(8) * 960, 60 + rng.next(8) * 20);
    // Some notes of a clip by id, or every note.
    let note_id = 1 + rng.next(4);
    let some = maybe(rng, json!([note_id]));
    match rng.next(86) {
        0 => json!({ "cmd": "add_track", "name": "T", "role": "bass" }),
        1 => json!({ "cmd": "insert_track", "before": track, "name": "Lead" }),
        2 => json!({ "cmd": "remove_track", "track": track }),
        3..=5 => json!({ "cmd": "add_clip", "track": track, "bars": 1 + rng.next(3),
                          "notes": notes(rng), "launch": rng.next(2) == 0 }),
        6 => json!({ "cmd": "remove_clip", "clip": clip }),
        7 | 8 => json!({ "cmd": "set_clip_length", "clip": clip, "len": len }),
        9 => json!({ "cmd": "write_notes", "clip": clip, "notes": notes(rng) }),
        10 => json!({ "cmd": "add_notes", "clip": clip, "notes": notes(rng) }),
        11 => json!({ "cmd": "remove_notes", "clip": clip, "ids": [1 + rng.next(4)] }),
        12 => json!({ "cmd": "move_notes", "clip": clip, "ids": [1 + rng.next(4)],
                      "ticks": i64::from(rng.next(9)) * 240 - 960,
                      "semitones": i64::from(rng.next(25)) - 12 }),
        13 | 14 => json!({ "cmd": "add_bus", "name": "B" }),
        15 => json!({ "cmd": "remove_bus", "bus": bus }),
        16 | 17 => json!({ "cmd": "set_send", "track": track, "bus": bus,
                            "level": maybe(rng, json!(0.5)) }),
        18 | 19 => json!({ "cmd": "add_insert", "strip": rng.of(&strip), "plugin": "clap:fx" }),
        20 => json!({ "cmd": "add_midi_effect", "track": track, "plugin": "clap:midi" }),
        21 | 22 => json!({ "cmd": "remove_insert", "insert": insert }),
        23 => json!({ "cmd": "move_insert", "insert": insert, "to": rng.next(4) }),
        24 | 25 => json!({ "cmd": "set_automation", "clip": clip, "target": rng.of(&target),
                           "points": points }),
        26 => json!({ "cmd": "set_automation", "clip": clip, "target": rng.of(&target),
                      "points": [{"tick": rng.next(u32::MAX), "value": 0.75}], "allow_tail": true }),
        27 | 28 => json!({ "cmd": "add_scene", "name": "S" }),
        29 => json!({ "cmd": "remove_scene", "scene": scene }),
        30 | 31 => json!({ "cmd": "set_scene_clip", "scene": scene, "track": track,
                            "clip": maybe(rng, json!(clip)) }),
        32 => json!({ "cmd": "set_song", "looped": rng.next(2) == 0,
                      "slots": [{ "scene": scene, "bars": 1 + rng.next(4) }] }),
        33 | 34 => {
            let offset = rng.next(4) * 480;
            json!({ "cmd": "place_clip", "clip": clip, "start": rng.next(8) * 3840, "len": len,
                    "offset": maybe(rng, json!(offset)) })
        }
        35 => json!({ "cmd": "remove_placement", "track": track, "start": rng.next(8) * 3840 }),
        36 => json!({ "cmd": "append_section", "scene": scene, "bars": 1 + rng.next(4) }),
        37 => json!({ "cmd": "set_loop_region",
                      "region": maybe(rng, json!({ "start": 0, "end": 3840 })) }),
        38 => json!({ "cmd": "set_instrument", "track": track, "plugin": rng.of(&plugin) }),
        39 => json!({ "cmd": "set_modulator", "track": track, "target": rng.of(&mod_target),
                      "modulator": maybe(rng, modulator) }),
        40 => {
            json!({ "cmd": "add_route", "from": port, "to": { "kind": "track", "track": track } })
        }
        41 => json!({ "cmd": "bind", "from": port, "when": {}, "track": track,
                      "target": rng.of(&target) }),
        42 => json!({ "cmd": "set_meter", "num": 1 + rng.next(7), "den": den }),
        43 => json!({ "cmd": locking, "target": rng.of(&lock) }),
        44 => json!({ "cmd": "set_owner", "track": track, "owner": maybe(rng, json!("Player")) }),
        45 => json!({ "cmd": "set_drum_map", "track": track, "drums": drums }),
        46 => {
            let ramp = rng.of(&[json!(true), json!(false)]).clone();
            json!({ "cmd": "set_tempo_change", "tick": change_at,
                    "bpm": maybe(rng, json!(bpm)), "ramp": maybe(rng, ramp) })
        }
        47 => rng
            .of(&[
                json!({ "cmd": "rename_track", "track": track, "name": "R" }),
                json!({ "cmd": "rename_bus", "bus": bus, "name": "R" }),
                json!({ "cmd": "rename_clip", "clip": clip, "name": "R" }),
                json!({ "cmd": "rename_scene", "scene": scene, "name": "R" }),
            ])
            .clone(),
        48 => json!({ "cmd": "set_role", "track": track, "role": "drums" }),
        49 => json!({ "cmd": "set_style", "player": "Player",
                      "style": maybe(rng, json!("Plays softly")) }),
        50 => json!({ "cmd": "set_mix", "track": track, "gain": maybe(rng, json!(gain)),
                      "pan": maybe(rng, json!(pan)), "mute": maybe(rng, json!(on)),
                      "solo": maybe(rng, json!(on)) }),
        51 => json!({ "cmd": "bypass_insert", "insert": insert, "bypass": on }),
        52 => json!({ "cmd": "set_insert_param", "insert": insert, "id": 2, "value": 0.5 }),
        53 => json!({ "cmd": "set_bus_mix", "bus": bus, "gain": maybe(rng, json!(gain)),
                      "pan": maybe(rng, json!(pan)), "mute": maybe(rng, json!(on)) }),
        54 => json!({ "cmd": "set_master_gain", "gain": gain }),
        55 => json!({ "cmd": "remove_route", "route": route }),
        56 => json!({ "cmd": "set_route", "route": route, "rules": maybe(rng, json!([])),
                      "enabled": maybe(rng, json!(on)) }),
        57 => json!({ "cmd": "unbind", "binding": binding }),
        58 => json!({ "cmd": "set_midi_out", "track": track, "port": maybe(rng, json!("Synth:0")),
                      "channel": maybe(rng, json!(channel)) }),
        59 => json!({ "cmd": "set_tempo", "bpm": 60 + rng.next(8) * 20 }),
        60 => json!({ "cmd": "set_swing", "swing": f64::from(rng.next(5)) / 4.0 }),
        61 => json!({ "cmd": "set_brief", "text": "Keep it dark" }),
        62 => json!({ "cmd": "import_midi", "data": midi_file() }),
        63 => rng
            .of(&[
                json!({ "cmd": "launch_clip", "clip": clip }),
                json!({ "cmd": "stop_clip", "track": track }),
                json!({ "cmd": "back_to_timeline", "track": track }),
            ])
            .clone(),
        64 => rng
            .of(&[
                json!({ "cmd": "launch_scene", "scene": scene }),
                json!({ "cmd": "play_song" }),
                json!({ "cmd": "play_timeline" }),
            ])
            .clone(),
        65 => {
            let armed = maybe(rng, json!(track));
            rng.of(&[
                json!({ "cmd": "play" }),
                json!({ "cmd": "stop" }),
                json!({ "cmd": "record", "track": armed }),
                json!({ "cmd": "record_scene", "scene": scene }),
                json!({ "cmd": "record_timeline", "start": {"punch_in": on} }),
                json!({ "cmd": "set_loop_enabled", "enabled": on }),
                json!({ "cmd": "set_record_settings", "settings": {"grid":240, "replace":on} }),
                json!({ "cmd": "arm_track", "track": track, "armed": on }),
                json!({ "cmd": "set_record_input", "track": track, "input": {"kind":"port","name":"Keys"} }),
            ])
            .clone()
        }
        66 => json!({ "cmd": "set_track_color", "track": track,
                      "color": rng.next(u32::from(crate::model::TRACK_COLORS) + 1) }),
        67 => json!({ "cmd": "duplicate_clip", "clip": clip }),
        // A grid of nothing and a strength past 1 now and then are refused.
        68 => json!({ "cmd": "quantize", "clip": clip, "ids": some.clone(),
                      "grid": rng.of(&[json!(0), json!(1), json!(240), json!(960), json!(7000)]),
                      "strength": f64::from(rng.next(6)) / 4.0, "ends": on }),
        69 => json!({ "cmd": "transpose", "clip": clip, "ids": some.clone(),
                      "semitones": i64::from(rng.next(49)) - 24 }),
        70 => json!({ "cmd": "humanize", "clip": clip, "ids": some.clone(),
                      "timing": rng.next(2000), "velocity": rng.next(128), "seed": rng.next(1000) }),
        71 => {
            let start = rng.next(8) * 3840;
            let at = start + [0, 120, 960, 3840, 8000][rng.next(5) as usize];
            json!({ "cmd": "split_placement", "track": track, "start": start, "at": at })
        }
        72 => json!({ "cmd": "join_placements", "track": track, "from": rng.next(8) * 3840,
                      "to": rng.next(8) * 3840 }),
        73 => json!({ "cmd": "split_clip", "clip": clip, "at": rng.next(9) * 480 }),
        74 => json!({ "cmd": "insert_time", "at": rng.next(10) * 1920, "len": rng.next(3) * 960 }),
        75 => json!({ "cmd": "delete_time", "from": rng.next(10) * 1920,
                      "len": rng.next(4) * 1920 }),
        // An empty name now and then is refused.
        76 => json!({ "cmd": "add_marker", "tick": rng.next(8) * 960,
                      "name": rng.of(&[json!("Verse"), json!(" "), json!("Chorus")]) }),
        77 => {
            json!({ "cmd": "move_marker", "marker": rng.pick(&markers), "tick": rng.next(8) * 960 })
        }
        78 => json!({ "cmd": "rename_marker", "marker": rng.pick(&markers), "name": "Bridge" }),
        79 => json!({ "cmd": "remove_marker", "marker": rng.pick(&markers) }),
        // A root of 12 now and then is refused.
        80 => {
            let scales = [json!("major"), json!("harmonic_minor"), json!("blues")];
            let key = json!({ "root": rng.next(13), "scale": rng.of(&scales) });
            json!({ "cmd": "set_key", "key": maybe(rng, key) })
        }
        81 => json!({ "cmd": "fold_to_scale", "clip": clip, "ids": some.clone() }),
        // A root high enough to leave 0..=127 now and then is refused.
        82 => json!({ "cmd": "stamp_chord", "clip": clip, "at": rng.next(16) * 240, "len": len,
                      "root": 30 + rng.next(100),
                      "quality": rng.of(&[json!("major"), json!("min7"), json!("dim")]),
                      "velocity": 1 + rng.next(127) }),
        // Bar 1, a den of 3 and half a signature now and then are refused.
        83 => {
            let signature = rng
                .of(&[
                    json!([7, 8]),
                    json!([3, 4]),
                    json!([5, 3]),
                    json!([null, null]),
                    json!([4, null]),
                ])
                .clone();
            json!({ "cmd": "set_meter_change", "bar": 1 + rng.next(9),
                    "num": signature[0], "den": signature[1] })
        }
        84 => {
            json!({ "cmd": "set_midi_lane", "clip": clip, "lane": {"kind":"cc", "controller":rng.next(130)},
                      "allow_tail": rng.next(2) == 1,
                      "points": [{"tick": rng.next(32)*240, "value":rng.next(130), "shape":"linear"}] })
        }
        _ => json!({ "cmd": "set_param", "track": track, "plugin": "clap:synth", "id": 1,
                     "value": 0.5 }),
    }
}

#[test]
fn whatever_the_commands_make_a_file_can_hold() {
    let mut applied = 0;
    for seed in 1..=6u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut session = Session::default();
        for step in 0..1500 {
            let cmd = command(&mut rng, &session.project);
            let tx = Transaction {
                author: Author::User,
                label: cmd.to_string(),
                at: At::Now,
                cmds: vec![serde_json::from_value::<Command>(cmd.clone()).expect("a command")],
            };
            // A refusal is fine; a project that breaks a rule panics in apply_tx.
            let Ok(done) = apply_tx(session.clone(), &tx, 0) else {
                continue;
            };
            session = done.session;
            applied += 1;
            if step % 50 == 0 {
                let content = Content::of(&session.project, &session.perf, Vec::new());
                let bytes =
                    encode(&content, None, false).unwrap_or_else(|why| panic!("{cmd}: {why}"));
                assert_eq!(decode(&bytes).unwrap().content, content);
            }
        }
    }
    assert!(
        applied > 3000,
        "too few commands applied to mean much: {applied}"
    );
}

fn one(rng: &mut Rng, project: &Project) -> Transaction {
    let cmd = command(rng, project);
    Transaction {
        author: Author::User,
        label: cmd.to_string(),
        at: At::Now,
        cmds: vec![serde_json::from_value::<Command>(cmd).expect("a command")],
    }
}

/// What each id names in `project`: the kind of object, and its allocation
/// where it has one.
fn objects(project: &Project) -> BTreeMap<u32, (&'static str, Option<*const ()>)> {
    use std::sync::Arc;
    let mut named = BTreeMap::new();
    let inserts = project
        .tracks
        .iter()
        .flat_map(|t| &t.inserts)
        .chain(project.buses.iter().flat_map(|b| &b.inserts))
        .chain(&project.master.inserts);
    for insert in inserts {
        named.insert(
            insert.id.0,
            ("insert", Some(Arc::as_ptr(&insert.allocation))),
        );
    }
    for track in &project.tracks {
        named.insert(track.id.0, ("track", Some(Arc::as_ptr(&track.allocation))));
        for clip in &track.clips {
            named.insert(clip.id.0, ("clip", None));
        }
    }
    for bus in &project.buses {
        named.insert(bus.id.0, ("bus", Some(Arc::as_ptr(&bus.allocation))));
    }
    named.extend(project.scenes.iter().map(|s| (s.id.0, ("scene", None))));
    named.extend(project.markers.iter().map(|m| (m.id.0, ("marker", None))));
    named.extend(project.routes.iter().map(|r| (r.id.0, ("route", None))));
    named.extend(project.bindings.iter().map(|b| (b.id.0, ("binding", None))));
    named
}

/// After a queued change, immediate commands applied to the prepared project
/// and replayed onto the sounding one leave every id both projects hold
/// naming the same kind of object, with the same allocation where it has one.
#[test]
fn replayed_commands_keep_one_numbering_on_both_sides_of_a_bar() {
    use crate::conductor::replay_onto;
    use std::sync::Arc;
    let tx = |cmds| Transaction {
        author: Author::User,
        label: "queued".into(),
        at: At::Now,
        cmds,
    };
    let mut replayed = 0;
    for seed in 1..=4u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut base = Session::default();
        for _ in 0..300 {
            if let Ok(done) = apply_tx(base.clone(), &one(&mut rng, &base.project), 0) {
                base = done.session;
            }
        }
        let queued = serde_json::from_value(json!([
            { "cmd": "add_track", "name": "Queued" },
            { "cmd": "add_bus", "name": "Queued" },
            { "cmd": "add_scene", "name": "Queued" },
            { "cmd": "add_marker", "tick": 0, "name": "Queued" },
        ]))
        .unwrap();
        let mut prepared = apply_tx(base.clone(), &tx(queued), 0).unwrap().session;
        let mut sounding = base;
        for _ in 0..400 {
            let now = one(&mut rng, &prepared.project);
            let Ok(done) = apply_tx(prepared.clone(), &now, 0) else {
                continue;
            };
            // The allocations the first application gave the tracks it added.
            let new = |t: &&Arc<crate::model::Track>| {
                !prepared
                    .project
                    .tracks
                    .iter()
                    .any(|p| Arc::ptr_eq(&p.allocation, &t.allocation))
            };
            let mut tracks: Vec<_> = done
                .session
                .project
                .tracks
                .iter()
                .filter(new)
                .map(|t| t.allocation.clone())
                .collect();
            let sides = [&prepared.project, &done.session.project];
            if let Ok(session) = replay_onto(&sounding, sides, &done.created, &now, 0, &mut tracks)
            {
                sounding = session;
                replayed += 1;
            }
            prepared = done.session;
            let theirs = objects(&sounding.project);
            for (id, ours) in objects(&prepared.project) {
                if let Some(there) = theirs.get(&id) {
                    assert_eq!(&ours, there, "id {id} after {}", now.label);
                }
            }
        }
    }
    assert!(replayed > 300, "too few replays to mean much: {replayed}");
}
