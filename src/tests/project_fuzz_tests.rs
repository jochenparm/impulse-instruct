// ─── tests/project_fuzz_tests.rs ────────────────────────────────────────────
// Whatever the commands make of a project, a file must be able to hold it:
// random commands, and after each the project passes `check` (apply_tx holds
// it to that in tests) and reads back from a file as it is.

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
    let inserts: Vec<u32> = crate::projects::file::slots(project)
        .into_keys()
        .filter_map(|slot| match slot {
            crate::engine::supervisor::SlotKey::Insert { insert } => Some(insert.0),
            _ => None,
        })
        .collect();
    let (track, clip) = (rng.pick(&tracks), rng.pick(&clips));
    let (bus, scene, insert) = (rng.pick(&buses), rng.pick(&scenes), rng.pick(&inserts));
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
    let modulator = json!({ "shape": "saw", "period_ticks": 960, "min": 0.0, "max": 1.0 });
    match rng.next(46) {
        0 | 1 => json!({ "cmd": "add_track", "name": "T", "role": "bass" }),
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
        18..=20 => json!({ "cmd": "add_insert", "strip": rng.of(&strip), "plugin": "clap:fx" }),
        21 | 22 => json!({ "cmd": "remove_insert", "insert": insert }),
        23 => json!({ "cmd": "move_insert", "insert": insert, "to": rng.next(4) }),
        24..=26 => json!({ "cmd": "set_automation", "clip": clip, "target": rng.of(&target),
                            "points": points }),
        27 | 28 => json!({ "cmd": "add_scene", "name": "S" }),
        29 => json!({ "cmd": "remove_scene", "scene": scene }),
        30 | 31 => json!({ "cmd": "set_scene_clip", "scene": scene, "track": track,
                            "clip": maybe(rng, json!(clip)) }),
        32 => json!({ "cmd": "set_song", "looped": rng.next(2) == 0,
                      "slots": [{ "scene": scene, "bars": 1 + rng.next(4) }] }),
        33 | 34 => json!({ "cmd": "place_clip", "clip": clip, "start": rng.next(8) * 3840,
                            "len": len }),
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
