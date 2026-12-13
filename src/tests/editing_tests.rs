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
use crate::model::{Clip, ClipId, LockTarget, Note, Placement, TrackId};
use crate::sequencer::render::EventKind;

pub(super) fn run(session: Session, author: Author, cmds: Value) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds: serde_json::from_value(cmds).unwrap(),
    };
    apply_tx(session, &tx, 0)
}

pub(super) fn edit(session: Session, cmds: Value) -> Session {
    run(session, Author::User, cmds).unwrap().session
}

pub(super) fn refusal(session: &Session, author: Author, cmds: Value) -> String {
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

pub(super) fn agent(name: &str) -> Author {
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

#[test]
fn an_automatic_clip_name_is_free_even_past_the_largest_number() {
    let names = |name: &str| {
        let s = edit(
            bass(),
            json!([
                { "cmd": "add_clip", "track": 0, "name": name },
                { "cmd": "duplicate_clip", "clip": 2 },
                { "cmd": "duplicate_clip", "clip": 2 },
            ]),
        );
        let clips = &s.project.tracks[0].clips;
        clips.iter().map(|c| c.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(names("Lead 12"), ["Bass", "Lead 12", "Lead 14", "Lead 13"]);
    assert_eq!(
        names("Lead 4294967295"),
        [
            "Bass",
            "Lead 4294967295",
            "Lead 4294967297",
            "Lead 4294967296"
        ]
    );
}

#[test]
fn duplicating_again_after_undo_creates_a_fresh_clip_under_the_reused_id() {
    let (handle, _ports, _) = crate::conductor::spawn(bass(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let source = clip(&handle.view().session, 1);
    let duplicate = || {
        let tx = Transaction {
            author: Author::User,
            at: At::Now,
            label: "Duplicate".into(),
            cmds: vec![Command::DuplicateClip { clip: source.id }],
        };
        let done = handle.submit(tx).recv_timeout(wait).unwrap().unwrap();
        assert_eq!(done.created, [Created::Clip(ClipId(2))]);
        clip(&handle.view().session, 2)
    };
    let first = duplicate();
    assert!(!first.same_instance(&source));
    assert_eq!(
        handle.undo().recv_timeout(wait).unwrap().as_deref(),
        Some("Duplicate")
    );
    assert!(source.same_instance(&clip(&handle.view().session, 1)));
    let replacement = duplicate();
    assert_eq!(replacement, first);
    assert!(!replacement.same_instance(&first));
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
        json!([{ "cmd": "quantize", "clip": 1, "ids": [1], "grid": 240, "strength": 0.5,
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
        json!([{ "cmd": "quantize", "clip": 1, "ids": ids, "grid": grid,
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
        json!([{ "cmd": "transpose", "clip": 1, "ids": [1, 2], "semitones": -12 }]),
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
    let below = json!([{ "cmd": "transpose", "clip": 1, "ids": [2], "semitones": -109 }]);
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
        json!([{ "cmd": "humanize", "clip": 1, "ids": [3], "timing": 500, "velocity": 50,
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
            ids: None,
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
const CLIP_EDITS: [&str; 8] = [
    "delete_take",
    "duplicate_clip",
    "flatten_comp",
    "humanize",
    "pick_take",
    "quantize",
    "split_clip",
    "transpose",
];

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

// ─── split and join on the timeline ──────────────────────────────────────────

/// Track 0 "Keys" and its one-bar clip 1: pitch 40 at 0, 50 at 1920, and 45
/// at 960 on every second pass only; placed for two bars from 0, playing.
fn arranged() -> Session {
    edit(
        Session::default(),
        json!([
            { "cmd": "add_track", "name": "Keys" },
            { "cmd": "add_clip", "track": 0, "name": "Keys", "notes": [
                { "start": 0, "len": 240, "pitch": 40 },
                { "start": 1920, "len": 240, "pitch": 50 },
                { "start": 960, "len": 240, "pitch": 45, "cond": { "a": 2, "b": 2 } },
            ] },
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 7680 },
            { "cmd": "play" },
        ]),
    )
}

/// The note events of `s` over `frames` ticks (one tick a frame).
fn heard(s: &Session, frames: u32) -> Vec<(u32, EventKind)> {
    let mut events = super::timeline_tests::rendered(s, 256, frames);
    events.retain(|(_, e)| matches!(e, EventKind::NoteOn { .. } | EventKind::NoteOff { .. }));
    events
}

fn split(s: Session, start: u32, at: u32) -> Session {
    edit(
        s,
        json!([{ "cmd": "split_placement", "track": 0, "start": start, "at": at }]),
    )
}

#[test]
fn a_split_placement_goes_on_where_it_stopped_and_counts_its_passes_on() {
    let s = split(arranged(), 0, 2880);
    let timeline: Vec<(u32, u32, u32)> = s.project.tracks[0]
        .timeline
        .iter()
        .map(|p| (p.start, p.len, p.offset))
        .collect();
    assert_eq!(timeline, [(0, 2880, 0), (2880, 4800, 2880)]);
    let before = heard(&arranged(), 8000);
    // The second pass's 45 (at 4800) still plays: the passes count on.
    assert!(before.contains(&(
        4800,
        EventKind::NoteOn {
            pitch: 45,
            vel: 100
        }
    )));
    assert_eq!(heard(&s, 8000), before);
    // Split again inside the second half: still the same.
    assert_eq!(heard(&split(s, 2880, 5500), 8000), before);
    // A note sounding across the split ends there.
    let cut = heard(&split(arranged(), 0, 2000), 8000);
    let mut expected = before.clone();
    let off = expected
        .iter()
        .position(|e| *e == (2160, EventKind::NoteOff { pitch: 50 }))
        .unwrap();
    expected[off] = (2000, EventKind::NoteOff { pitch: 50 });
    expected.sort_by_key(|(frame, e)| (*frame, matches!(e, EventKind::NoteOn { .. })));
    assert_eq!(cut, expected);
}

#[test]
fn a_placement_with_an_offset_starts_inside_its_clip_and_its_automation_too() {
    let s = edit(
        split(arranged(), 0, 1000),
        json!([
            { "cmd": "remove_placement", "track": 0, "start": 0 },
            { "cmd": "set_automation", "clip": 1, "target": { "id": 7 },
              "points": [{ "tick": 0, "value": 0.0 }, { "tick": 1920, "value": 1.0 }] },
        ]),
    );
    let events = super::timeline_tests::rendered(&s, 256, 3000);
    let Some((1000, EventKind::Param { value, .. })) = events.first().copied() else {
        panic!("the automation starts with the placement: {events:?}");
    };
    assert!((value - 1000.0 / 1920.0).abs() < 1e-9, "{value}");
    assert_eq!(
        heard(&s, 3000),
        [
            (
                1920,
                EventKind::NoteOn {
                    pitch: 50,
                    vel: 100
                }
            ),
            (2160, EventKind::NoteOff { pitch: 50 }),
        ]
    );
}

#[test]
fn a_split_placement_exports_and_saves_as_it_plays() {
    let s = split(arranged(), 0, 2880);
    assert_eq!(
        crate::midi::file::export(&s.project),
        crate::midi::file::export(&arranged().project)
    );
    use crate::projects::{file::Content, folder};
    let content = Content::of(&s.project, &s.perf, Vec::new());
    let files = folder::files(&content).unwrap();
    assert_eq!(folder::read(&files).unwrap(), content);
}

#[test]
fn place_clip_may_start_inside_the_clip_and_old_calls_start_at_its_beginning() {
    let s = edit(
        arranged(),
        json!([
            { "cmd": "remove_placement", "track": 0, "start": 0 },
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 960, "offset": 1920 },
            { "cmd": "place_clip", "clip": 1, "start": 3840, "len": 960 },
        ]),
    );
    let offsets: Vec<u32> = s.project.tracks[0]
        .timeline
        .iter()
        .map(|p| p.offset)
        .collect();
    assert_eq!(offsets, [1920, 0]);
    assert_eq!(
        heard(&s, 4800)[..2],
        [
            (
                0,
                EventKind::NoteOn {
                    pitch: 50,
                    vel: 100
                }
            ),
            (240, EventKind::NoteOff { pitch: 50 })
        ]
    );
    let old: Command =
        serde_json::from_value(json!({ "cmd": "place_clip", "clip": 1, "start": 0, "len": 960 }))
            .unwrap();
    assert!(!serde_json::to_string(&old).unwrap().contains("offset"));
}

#[test]
fn split_placement_refuses_a_tick_outside_it_and_a_placement_that_is_not_there() {
    let s = arranged();
    let at = |start: u32, at: u32| json!([{ "cmd": "split_placement", "track": 0, "start": start, "at": at }]);
    assert_eq!(
        refusal(&s, Author::User, at(0, 7680)),
        "tick 7680 is not inside the placement from tick 0 to 7680"
    );
    assert!(refusal(&s, Author::User, at(0, 0)).contains("not inside"));
    assert_eq!(
        refusal(&s, Author::User, at(5, 100)),
        "there is no placement at tick 5 on track 0"
    );
}

/// `arranged()` with clip 1 placed for 6000 ticks from 0 and clip 2 (pitch
/// 60 at 0) for half a bar from 7680.
fn two_placements() -> Session {
    edit(
        arranged(),
        json!([
            { "cmd": "remove_placement", "track": 0, "start": 0 },
            { "cmd": "add_clip", "track": 0, "name": "Fill", "notes": [
                { "start": 0, "len": 240, "pitch": 60 },
            ] },
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 6000 },
            { "cmd": "place_clip", "clip": 2, "start": 7680, "len": 1920 },
        ]),
    )
}

#[test]
fn joined_placements_become_one_clip_that_sounds_as_they_did() {
    let s = two_placements();
    let done = run(
        s.clone(),
        Author::User,
        json!([{ "cmd": "join_placements", "track": 0, "from": 0, "to": 7680 }]),
    )
    .unwrap();
    assert_eq!(done.created, [Created::Clip(ClipId(3))]);
    let joined = done.session;
    let track = &joined.project.tracks[0];
    assert_eq!(
        track.timeline,
        [Placement {
            clip: ClipId(3),
            start: 0,
            len: 9600,
            offset: 0
        }]
    );
    assert_eq!(track.clips.len(), 3, "the joined clips stay");
    let clip = clip(&joined, 3);
    assert_eq!(
        (clip.name.as_str(), clip.len, clip.next_note),
        ("Keys 2", 9600, 7)
    );
    let laid: Vec<(u32, u32, u8)> = clip
        .notes
        .iter()
        .map(|n| (n.start, n.len, n.pitch))
        .collect();
    // The second pass's 45 plays, the first's does not; 50 is cut at 6000.
    assert_eq!(
        laid,
        [
            (0, 240, 40),
            (1920, 240, 50),
            (3840, 240, 40),
            (4800, 240, 45),
            (5760, 240, 50),
            (7680, 240, 60)
        ]
    );
    assert!(
        clip.notes
            .iter()
            .all(|n| n.cond == crate::model::Cond::ALWAYS)
    );
    assert_eq!(heard(&joined, 10000), heard(&s, 10000));
}

#[test]
fn join_refuses_missing_ends_a_reversed_range_and_too_long_a_clip() {
    let s = two_placements();
    let join = |from: u32, to: u32| json!([{ "cmd": "join_placements", "track": 0, "from": from, "to": to }]);
    assert_eq!(
        refusal(&s, Author::User, join(0, 7000)),
        "there is no placement at tick 7000 on track 0"
    );
    assert_eq!(
        refusal(&s, Author::User, join(7680, 0)),
        "the placement at tick 0 comes before the one at tick 7680"
    );
    let far = edit(
        s,
        json!([{ "cmd": "place_clip", "clip": 2, "start": 300000, "len": 960 }]),
    );
    assert!(refusal(&far, Author::User, join(0, 300000)).contains("longer than"));
}

#[test]
fn only_a_tracks_player_splits_and_joins_its_placements_and_locks_hold() {
    let s = edit(
        two_placements(),
        json!([
            { "cmd": "add_track", "name": "Drums" },
            { "cmd": "set_owner", "track": 0, "owner": "Pianist" },
            { "cmd": "set_owner", "track": 3, "owner": "Drummer" },
        ]),
    );
    for cmd in [
        json!({ "cmd": "split_placement", "track": 0, "start": 0, "at": 100 }),
        json!({ "cmd": "join_placements", "track": 0, "from": 0, "to": 7680 }),
    ] {
        let list = json!([cmd]);
        assert!(
            run(s.clone(), agent("Pianist"), list.clone()).is_ok(),
            "{cmd}"
        );
        assert!(
            refusal(&s, agent("Drummer"), list.clone()).contains("belongs to Pianist"),
            "{cmd}"
        );
        let lock = json!([{ "cmd": "lock", "target": { "kind": "clip", "id": 2 } }]);
        let locked = edit(s.clone(), lock);
        let by_player = run(locked.clone(), agent("Pianist"), list.clone());
        if cmd["cmd"] == "join_placements" {
            assert!(matches!(
                by_player,
                Err(Refusal::Locked(LockTarget::Clip(ClipId(2))))
            ));
        } else {
            assert!(by_player.is_ok(), "clip 2 is not split");
        }
        assert!(run(locked, Author::User, list).is_ok());
    }
}

// ─── split a clip ────────────────────────────────────────────────────────────

/// `bass()` with notes 5 (crossing tick 1920) and 6, automation from 0 to 1
/// over the first 3000 ticks, and clip 1 in scene 2.
fn to_split() -> Session {
    edit(
        bass(),
        json!([
            { "cmd": "add_notes", "clip": 1, "notes": [
                { "start": 1800, "len": 300, "pitch": 55 },
                { "start": 2000, "len": 100, "pitch": 57 },
            ] },
            { "cmd": "set_automation", "clip": 1, "target": { "id": 7 },
              "points": [{ "tick": 0, "value": 0.0 }, { "tick": 3000, "value": 1.0 }] },
            { "cmd": "add_scene", "name": "A" },
            { "cmd": "set_scene_clip", "scene": 2, "track": 0, "clip": 1 },
        ]),
    )
}

#[test]
fn a_split_clip_keeps_the_start_and_gives_the_rest_to_a_new_clip_beside_it() {
    let original = to_split();
    let source = clip(&original, 1);
    let done = run(
        original,
        Author::User,
        json!([{ "cmd": "split_clip", "clip": 1, "at": 1920 }]),
    )
    .unwrap();
    assert_eq!(done.created, [Created::Clip(ClipId(3))]);
    let s = done.session;
    let (first, second) = (clip(&s, 1), clip(&s, 3));
    assert!(first.same_instance(&source));
    assert!(!second.same_instance(&source));
    assert_eq!((first.len, second.len), (1920, 1920));
    // The note crossing the split stays in the first part and ends there.
    assert_eq!(
        notes(&s, 1),
        [
            (4, 10, 20, 50, 100),
            (2, 100, 100, 43, 100),
            (1, 250, 200, 40, 90),
            (5, 1800, 120, 55, 100)
        ]
    );
    assert_eq!(
        notes(&s, 3),
        [(6, 80, 100, 57, 100), (3, 1910, 10, 47, 100)]
    );
    assert_eq!((second.name.as_str(), second.next_note), ("Bass 2", 7));
    assert_eq!(first.automation, clip(&to_split(), 1).automation);
    let ramp: Vec<(u32, f64)> = second.automation[0]
        .points
        .iter()
        .map(|p| (p.tick, p.value))
        .collect();
    assert_eq!(ramp, [(0, 0.64), (1080, 1.0)]);
    let order: Vec<u32> = s.project.tracks[0].clips.iter().map(|c| c.id.0).collect();
    assert_eq!(order, [1, 3]);
    assert_eq!(s.project.scenes[0].clips[&TrackId(0)], ClipId(1));
}

#[test]
fn split_clip_leaves_a_clip_the_timeline_plays_alone() {
    let placed = edit(
        to_split(),
        json!([{ "cmd": "place_clip", "clip": 1, "start": 0, "len": 3840 }]),
    );
    let split = json!([{ "cmd": "split_clip", "clip": 1, "at": 1920 }]);
    assert_eq!(
        refusal(&placed, Author::User, split.clone()),
        "clip 1 is placed on the Timeline: split its placements on the Timeline instead"
    );
    let unplaced = edit(
        placed,
        json!([{ "cmd": "remove_placement", "track": 0, "start": 0 }]),
    );
    assert!(run(unplaced, Author::User, split).is_ok());
}

#[test]
fn split_clip_refuses_a_tick_outside_the_clip_and_follows_owners_and_locks() {
    let s = to_split();
    let at = |at: u32| json!([{ "cmd": "split_clip", "clip": 1, "at": at }]);
    assert_eq!(
        refusal(&s, Author::User, at(0)),
        "tick 0 is not inside clip 1, which is 3840 ticks long"
    );
    assert!(refusal(&s, Author::User, at(3840)).contains("not inside"));
    let s = edit(
        s,
        json!([{ "cmd": "set_owner", "track": 0, "owner": "Bassist" }]),
    );
    assert!(refusal(&s, agent("Drummer"), at(960)).contains("belongs to Bassist"));
    let s = edit(
        s,
        json!([{ "cmd": "lock", "target": { "kind": "clip", "id": 1 } }]),
    );
    assert!(matches!(
        run(s.clone(), agent("Bassist"), at(960)),
        Err(Refusal::Locked(LockTarget::Clip(ClipId(1))))
    ));
    assert!(run(s, Author::User, at(960)).is_ok());
}

// ─── inserting and deleting time ─────────────────────────────────────────────

/// Track 0 with clip 1 placed over 0..3840 and 7680..11520, the tempo 100
/// from 3840 and 140 from 9600, and the loop over 1920..9600.
pub(super) fn song() -> Session {
    edit(
        Session::default(),
        json!([
            { "cmd": "add_track", "name": "Keys" },
            { "cmd": "add_clip", "track": 0 },
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 3840 },
            { "cmd": "place_clip", "clip": 1, "start": 7680, "len": 3840 },
            { "cmd": "set_tempo_change", "tick": 3840, "bpm": 100 },
            { "cmd": "set_tempo_change", "tick": 9600, "bpm": 140 },
            { "cmd": "set_loop_region", "region": { "start": 1920, "end": 9600 } },
        ]),
    )
}

/// (start, len, offset) of track 0's placements, the tempo changes, the
/// project's tempo and the loop region.
pub(super) type Times = (
    Vec<(u32, u32, u32)>,
    Vec<(u32, f64)>,
    f64,
    Option<(u32, u32)>,
);

pub(super) fn times(s: &Session) -> Times {
    let p = &s.project;
    (
        p.tracks[0]
            .timeline
            .iter()
            .map(|p| (p.start, p.len, p.offset))
            .collect(),
        p.tempo_changes.iter().map(|c| (c.tick, c.bpm)).collect(),
        p.tempo.bpm,
        p.loop_region.map(|r| (r.start, r.end)),
    )
}

pub(super) fn time(s: Session, cmd: &str, at: u32, len: u32) -> Session {
    let field = if cmd == "insert_time" { "at" } else { "from" };
    edit(s, json!([{ "cmd": cmd, field: at, "len": len }]))
}

#[test]
fn inserted_time_moves_what_follows_and_splits_a_placement_across_it() {
    assert_eq!(
        times(&time(song(), "insert_time", 1920, 960)),
        (
            vec![(0, 1920, 0), (2880, 1920, 1920), (8640, 3840, 0)],
            vec![(4800, 100.0), (10560, 140.0)],
            120.0,
            Some((2880, 10560))
        )
    );
    // At a placement's end nothing is split, and the loop around it grows.
    assert_eq!(
        times(&time(song(), "insert_time", 3840, 960)),
        (
            vec![(0, 3840, 0), (8640, 3840, 0)],
            vec![(4800, 100.0), (10560, 140.0)],
            120.0,
            Some((1920, 10560))
        )
    );
    // What sounded after the point sounds as late as the time inserted.
    let before = heard(&arranged(), 8000);
    let after = heard(&time(arranged(), "insert_time", 2880, 960), 9000);
    let moved: Vec<_> = before
        .into_iter()
        .map(|(frame, e)| (if frame >= 2880 { frame + 960 } else { frame }, e))
        .collect();
    assert_eq!(after, moved);
}

#[test]
fn deleted_time_cuts_what_lies_inside_and_keeps_the_tempo_after_the_cut() {
    assert_eq!(
        times(&time(song(), "delete_time", 1920, 7680)),
        (
            vec![(0, 1920, 0), (1920, 1920, 1920)],
            vec![(1920, 140.0)],
            120.0,
            None
        )
    );
    // From the song's start, the tempo that played after the cut becomes
    // the project's.
    assert_eq!(
        times(&time(song(), "delete_time", 0, 3840)),
        (
            vec![(3840, 3840, 0)],
            vec![(5760, 140.0)],
            100.0,
            Some((0, 5760))
        )
    );
    // A cut inside one placement leaves its two ends side by side.
    assert_eq!(
        times(&time(song(), "delete_time", 2000, 1000)).0,
        [(0, 2000, 0), (2000, 840, 3000), (6680, 3840, 0)]
    );
    // A cut where the tempo does not change adds no change.
    assert_eq!(
        times(&time(song(), "delete_time", 4000, 1000)).1,
        [(3840, 100.0), (8600, 140.0)]
    );
}

#[test]
fn time_refuses_nothing_to_insert_or_delete_and_running_past_the_end() {
    let s = song();
    for cmd in [
        json!([{ "cmd": "insert_time", "at": 0, "len": 0 }]),
        json!([{ "cmd": "delete_time", "from": 0, "len": 0 }]),
        json!([{ "cmd": "delete_time", "from": u32::MAX, "len": 2 }]),
    ] {
        assert!(
            refusal(&s, Author::User, cmd.clone()).contains("at least one tick"),
            "{cmd}"
        );
    }
    let far = edit(
        s,
        json!([{ "cmd": "place_clip", "clip": 1, "start": u32::MAX - 1000, "len": 500 }]),
    );
    assert_eq!(
        refusal(
            &far,
            Author::User,
            json!([{ "cmd": "insert_time", "at": 0, "len": 960 }])
        ),
        "the timeline would run past its end"
    );
}

#[test]
fn the_producer_moves_every_track_in_time_a_player_only_its_own_and_locks_hold() {
    let s = edit(
        two_placements(),
        json!([
            { "cmd": "add_track", "name": "Drums" },
            { "cmd": "add_clip", "track": 3 },
            { "cmd": "place_clip", "clip": 4, "start": 0, "len": 3840 },
            { "cmd": "set_owner", "track": 0, "owner": "Pianist" },
            { "cmd": "set_owner", "track": 3, "owner": "Drummer" },
        ]),
    );
    for cmd in ["insert_time", "delete_time"] {
        let field = if cmd == "insert_time" { "at" } else { "from" };
        let early = json!([{ "cmd": cmd, field: 0, "len": 960 }]);
        let late = json!([{ "cmd": cmd, field: 5000, "len": 960 }]);
        assert!(
            run(s.clone(), agent("Producer"), early.clone()).is_ok(),
            "{cmd}"
        );
        assert!(
            refusal(&s, agent("Pianist"), early.clone()).contains("belongs to Drummer"),
            "{cmd}"
        );
        assert!(
            run(s.clone(), agent("Pianist"), late).is_ok(),
            "{cmd}: only its own move"
        );
        let lock = json!([{ "cmd": "lock", "target": { "kind": "track", "id": 3 } }]);
        let locked = edit(s.clone(), lock);
        assert!(
            matches!(
                run(locked.clone(), agent("Producer"), early.clone()),
                Err(Refusal::Locked(LockTarget::Track(TrackId(3))))
            ),
            "{cmd}"
        );
        assert!(run(locked, Author::User, early).is_ok(), "{cmd}");
    }
}
