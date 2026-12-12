// ─── tests/editing_tests.rs ──────────────────────────────────────────────────
// The everyday editing commands: duplicate, quantize, transpose, humanize,
// split and join, inserting and deleting time, and markers.  Each is one
// pure step, refused with a reason, and held to locks and owners.

use std::time::Duration;

use serde_json::{Value, json};

use crate::agent::tools::{PluginInfo, Stage, World, player_tools, producer_tools, run_tool};
use crate::command::{
    Applied, At, Author, Command, Created, Refusal, Session, Transaction, apply_tx,
};
use crate::llm::chat::ToolCall;
use crate::model::{Clip, ClipId, LockTarget, Note, TrackId};

fn run(session: Session, author: Author, cmds: Value) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds: serde_json::from_value(cmds).unwrap(),
    };
    apply_tx(session, &tx, 0)
}

fn edit(session: Session, cmds: Value) -> Session {
    run(session, Author::User, cmds).unwrap().session
}

fn refusal(session: &Session, author: Author, cmds: Value) -> String {
    run(session.clone(), author, cmds).unwrap_err().to_string()
}

fn clip(session: &Session, id: u32) -> Clip {
    Clip::clone(session.project.clip(ClipId(id)).unwrap().1)
}

/// (id, start, len, pitch, vel) of each note of clip `id`, in order.
fn notes(session: &Session, id: u32) -> Vec<(u32, u32, u32, u8, u8)> {
    clip(session, id)
        .notes
        .iter()
        .map(|n: &Note| (n.id, n.start, n.len, n.pitch, n.vel))
        .collect()
}

/// Track 0 "Bass" and its one-bar clip 1 "Bass" (3840 ticks) with notes 1 to
/// 4 at 250, 100, 3830 and 10.
fn bass() -> Session {
    edit(
        Session::default(),
        json!([
            { "cmd": "add_track", "name": "Bass" },
            { "cmd": "add_clip", "track": 0, "name": "Bass", "notes": [
                { "start": 250, "len": 200, "pitch": 40, "vel": 90 },
                { "start": 100, "len": 100, "pitch": 43 },
                { "start": 3830, "len": 10, "pitch": 47 },
                { "start": 10, "len": 20, "pitch": 50 },
            ] },
        ]),
    )
}

/// `bass()` and track 2 "Drums" with clip 3, the Drummer's; the Bassist owns
/// track 0.
fn band() -> Session {
    edit(
        bass(),
        json!([
            { "cmd": "add_track", "name": "Drums" },
            { "cmd": "add_clip", "track": 2 },
            { "cmd": "set_owner", "track": 0, "owner": "Bassist" },
            { "cmd": "set_owner", "track": 2, "owner": "Drummer" },
        ]),
    )
}

fn agent(name: &str) -> Author {
    Author::Agent(name.into())
}

// ─── duplicate ───────────────────────────────────────────────────────────────

#[test]
fn a_duplicate_copies_the_clip_beside_it_under_the_next_free_number() {
    let s = edit(
        bass(),
        json!([
            { "cmd": "add_clip", "track": 0, "name": "Other" },
            { "cmd": "set_automation", "clip": 1, "target": { "id": 7 },
              "points": [{ "tick": 0, "value": 0.25 }, { "tick": 960, "value": 1.0 }] },
        ]),
    );
    let done = run(
        s,
        Author::User,
        json!([{ "cmd": "duplicate_clip", "clip": 1 }]),
    )
    .unwrap();
    assert_eq!(done.created, [Created::Clip(ClipId(3))]);
    let s = done.session;
    let (source, copy) = (clip(&s, 1), clip(&s, 3));
    assert_eq!(
        copy,
        Clip {
            id: ClipId(3),
            name: "Bass 2".into(),
            ..source
        }
    );
    let order: Vec<u32> = s.project.tracks[0].clips.iter().map(|c| c.id.0).collect();
    assert_eq!(order, [1, 3, 2], "the copy sits right after its source");
    // The next copies count on from the highest number they meet.
    let s = edit(s, json!([{ "cmd": "duplicate_clip", "clip": 1 }]));
    assert_eq!(clip(&s, 4).name, "Bass 3");
    let s = edit(s, json!([{ "cmd": "duplicate_clip", "clip": 3 }]));
    assert_eq!(clip(&s, 5).name, "Bass 4");
    assert_eq!(
        refusal(
            &s,
            Author::User,
            json!([{ "cmd": "duplicate_clip", "clip": 99 }])
        ),
        "there is no clip 99"
    );
}

// ─── quantize ────────────────────────────────────────────────────────────────

#[test]
fn quantize_moves_starts_onto_the_grid_and_keeps_ids_and_lengths() {
    let s = edit(
        bass(),
        json!([{ "cmd": "quantize", "clip": 1, "grid": 240, "strength": 1.0, "ends": false }]),
    );
    assert_eq!(
        notes(&s, 1),
        [
            (2, 0, 100, 43, 100),
            (4, 0, 20, 50, 100),
            (1, 240, 200, 40, 90),
            // Its nearest line is the clip's end, so it takes the one before.
            (3, 3600, 10, 47, 100),
        ]
    );
}

#[test]
fn quantize_by_half_moves_half_way_and_ends_follow_their_own_line() {
    let s = edit(
        bass(),
        json!([{ "cmd": "quantize", "clip": 1, "notes": [1], "grid": 240, "strength": 0.5,
                 "ends": false }]),
    );
    assert_eq!(notes(&s, 1)[2], (1, 245, 200, 40, 90));
    assert_eq!(notes(&s, 1).len(), 4);
    assert_eq!(notes(&s, 1)[1], (2, 100, 100, 43, 100), "only note 1 moved");
    let s = edit(
        bass(),
        json!([{ "cmd": "quantize", "clip": 1, "grid": 240, "strength": 1.0, "ends": true }]),
    );
    // 250..450 becomes 240..480; 10..30 ends on the line after its start.
    assert_eq!(
        notes(&s, 1),
        [
            (2, 0, 240, 43, 100),
            (4, 0, 240, 50, 100),
            (1, 240, 240, 40, 90),
            (3, 3600, 240, 47, 100),
        ]
    );
}

#[test]
fn quantize_refuses_a_grid_of_nothing_a_strength_past_one_and_unknown_notes() {
    let s = bass();
    let q = |grid: u32, strength: f32, ids: Value| {
        json!([{ "cmd": "quantize", "clip": 1, "notes": ids, "grid": grid,
                 "strength": strength, "ends": false }])
    };
    assert!(refusal(&s, Author::User, q(0, 1.0, Value::Null)).contains("grid of 0"));
    assert!(refusal(&s, Author::User, q(240, 1.5, Value::Null)).contains("strength 1.5"));
    assert_eq!(
        refusal(&s, Author::User, q(240, 1.0, json!([9]))),
        "clip 1 has no note 9"
    );
}

// ─── transpose ───────────────────────────────────────────────────────────────

#[test]
fn transpose_shifts_the_named_notes_and_refuses_the_whole_edit_past_the_range() {
    let s = edit(
        bass(),
        json!([{ "cmd": "transpose", "clip": 1, "notes": [1, 2], "semitones": -12 }]),
    );
    let pitches: Vec<(u32, u8)> = notes(&s, 1).iter().map(|n| (n.0, n.3)).collect();
    assert_eq!(pitches, [(4, 50), (2, 31), (1, 28), (3, 47)]);
    let s = edit(
        s,
        json!([{ "cmd": "transpose", "clip": 1, "semitones": 77 }]),
    );
    assert_eq!(notes(&s, 1)[0].3, 127);
    // One note would pass 127: none moves.
    assert_eq!(
        refusal(
            &s,
            Author::User,
            json!([{ "cmd": "transpose", "clip": 1, "semitones": 1 }])
        ),
        "note 4 would leave the MIDI range"
    );
    let below = json!([{ "cmd": "transpose", "clip": 1, "notes": [2], "semitones": -109 }]);
    assert!(refusal(&s, Author::User, below).contains("note 2"));
    let far = json!([{ "cmd": "transpose", "clip": 1, "semitones": i32::MIN }]);
    assert!(refusal(&s, Author::User, far).contains("MIDI range"));
}

// ─── humanize ────────────────────────────────────────────────────────────────

fn humanized(timing: u32, velocity: u8, seed: u32) -> Vec<(u32, u32, u32, u8, u8)> {
    let s = edit(
        bass(),
        json!([{ "cmd": "humanize", "clip": 1, "timing": timing, "velocity": velocity,
                 "seed": seed }]),
    );
    notes(&s, 1)
}

#[test]
fn humanize_is_the_same_for_a_seed_and_stays_inside_the_clip_and_the_velocities() {
    assert_eq!(humanized(30, 10, 7), humanized(30, 10, 7));
    assert_ne!(humanized(30, 10, 7), humanized(30, 10, 8));
    assert_eq!(humanized(0, 0, 7), notes(&bass(), 1), "nothing to loosen");
    let before = notes(&bass(), 1);
    for seed in 0..50 {
        let after = humanized(30, 10, seed);
        for (id, start, len, pitch, vel) in after {
            let (_, was, was_len, was_pitch, was_vel) = *before.iter().find(|n| n.0 == id).unwrap();
            assert!(
                start.abs_diff(was) <= 30 && start < 3840,
                "seed {seed}: {start}"
            );
            assert!(vel.abs_diff(was_vel) <= 10, "seed {seed}: {vel}");
            assert_eq!((len, pitch), (was_len, was_pitch));
        }
    }
    // Far more than the clip holds: starts and velocities stop at the edges.
    let mut edges = (false, false, false, false);
    for seed in 0..50 {
        for (_, start, _, _, vel) in humanized(100_000, 255, seed) {
            assert!(start < 3840 && (1..=127).contains(&vel));
            edges.0 |= start == 0;
            edges.1 |= start == 3839;
            edges.2 |= vel == 1;
            edges.3 |= vel == 127;
        }
    }
    assert_eq!(edges, (true, true, true, true));
}

#[test]
fn humanize_moves_only_the_named_notes() {
    let s = edit(
        bass(),
        json!([{ "cmd": "humanize", "clip": 1, "notes": [3], "timing": 500, "velocity": 50,
                 "seed": 1 }]),
    );
    let (before, after) = (notes(&bass(), 1), notes(&s, 1));
    let unchanged = |list: &[(u32, u32, u32, u8, u8)]| -> Vec<_> {
        list.iter().copied().filter(|n| n.0 != 3).collect()
    };
    assert_eq!(unchanged(&after), unchanged(&before));
    assert_ne!(after, before);
}

// ─── owners, locks, undo and the agents ──────────────────────────────────────

#[test]
fn a_player_edits_only_its_own_clips_and_locks_hold_for_every_agent() {
    let s = band();
    for cmd in [
        json!({ "cmd": "duplicate_clip", "clip": 1 }),
        json!({ "cmd": "quantize", "clip": 1, "grid": 240, "strength": 1.0, "ends": true }),
        json!({ "cmd": "transpose", "clip": 1, "semitones": 2 }),
        json!({ "cmd": "humanize", "clip": 1, "timing": 10, "velocity": 5, "seed": 3 }),
    ] {
        let list = json!([cmd]);
        assert!(
            run(s.clone(), agent("Bassist"), list.clone()).is_ok(),
            "{cmd}"
        );
        // What a clip holds is its owner's alone, not even the Producer's.
        for other in ["Drummer", "Producer"] {
            assert_eq!(
                refusal(&s, agent(other), list.clone()),
                "track 0 belongs to Bassist; only Bassist may write it",
                "{cmd}"
            );
        }
        let locked = edit(
            s.clone(),
            json!([{ "cmd": "lock", "target": { "kind": "track", "id": 0 } }]),
        );
        assert!(matches!(
            run(locked.clone(), agent("Bassist"), list.clone()),
            Err(Refusal::Locked(LockTarget::Track(TrackId(0))))
        ));
        assert!(
            run(locked, Author::User, list).is_ok(),
            "the user is never locked out"
        );
    }
}

#[test]
fn a_quantize_through_the_conductor_is_one_undo_step() {
    let (handle, _ports, _) = crate::conductor::spawn(bass(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let tx = Transaction {
        author: Author::User,
        label: "Quantize".into(),
        at: At::Now,
        cmds: vec![Command::Quantize {
            clip: ClipId(1),
            notes: None,
            grid: 240,
            strength: 1.0,
            ends: true,
        }],
    };
    handle.submit(tx).recv_timeout(wait).unwrap().unwrap();
    assert_ne!(notes(&handle.view().session, 1), notes(&bass(), 1));
    assert_eq!(
        handle.undo().recv_timeout(wait).unwrap().as_deref(),
        Some("Quantize")
    );
    assert_eq!(notes(&handle.view().session, 1), notes(&bass(), 1));
}

/// Run tool `name` for whoever `stage` speaks for; whether it was staged, and
/// what came back.
fn tool(stage: &mut Stage, name: &str, args: Value) -> (bool, String) {
    let players = crate::agent::jam::band(&stage.session.project);
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &players,
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let call = ToolCall {
        id: "c".into(),
        name: name.into(),
        args,
    };
    let result = run_tool(stage, &world, &call);
    (result.ok, result.content)
}

/// The editing commands a player is offered for its own clips.
const CLIP_EDITS: [&str; 4] = ["duplicate_clip", "humanize", "quantize", "transpose"];

#[test]
fn the_producer_has_every_edit_and_a_player_the_clip_edits_for_its_own_track() {
    let names = |tools: Vec<crate::llm::chat::ToolDef>| -> Vec<String> {
        tools.into_iter().map(|t| t.name).collect()
    };
    let (producer, player) = (names(producer_tools()), names(player_tools()));
    for edit in CLIP_EDITS {
        assert!(producer.iter().any(|n| n == edit), "{edit}");
        assert!(player.iter().any(|n| n == edit), "{edit}");
    }
    let mut stage = Stage::for_player(band(), "Drummer");
    let args = json!({ "clip": 3, "semitones": 12 });
    let (ok, why) = tool(&mut stage, "transpose", args);
    assert!(ok, "{why}");
    let (ok, why) = tool(
        &mut stage,
        "transpose",
        json!({ "clip": 1, "semitones": 12 }),
    );
    assert!(!ok && why.contains("not yours"), "{why}");
}
