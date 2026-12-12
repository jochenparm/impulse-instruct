// ─── tests/join_tests.rs ─────────────────────────────────────────────────────
// Joining placements keeps the music: the renderer plays the joined clip
// pass by pass as it played the placements, chance, conditions, ratchets and
// swing included, or the join is refused with the reason.

use serde_json::{Value, json};

use super::editing_tests::{edit, refusal};
use crate::command::{Author, Session};
use crate::model::{Clip, ClipId, Cond};
use crate::sequencer::render::EventKind;

/// Track 0 with clip 1 holding `notes`, arranged by `arrange`, playing.
fn song(notes: Value, arrange: Value) -> Session {
    let s = edit(
        Session::default(),
        json!([
            { "cmd": "add_track", "name": "Keys" },
            { "cmd": "add_clip", "track": 0, "name": "Keys", "notes": notes },
        ]),
    );
    edit(edit(s, arrange), json!([{ "cmd": "play" }]))
}

/// The note events of `s` over its first `ticks` ticks (one tick a frame).
fn heard(s: &Session, ticks: u32) -> Vec<(u32, EventKind)> {
    let mut events = super::timeline_tests::rendered(s, 256, ticks);
    events.retain(|(_, e)| matches!(e, EventKind::NoteOn { .. } | EventKind::NoteOff { .. }));
    events
}

fn join(from: u32, to: u32) -> Value {
    json!([{ "cmd": "join_placements", "track": 0, "from": from, "to": to }])
}

/// `s` with its placements from `from` to `to` joined into clip 2, after
/// checking the first `ticks` ticks sound as they did.
fn joined_alike(s: &Session, from: u32, to: u32, ticks: u32) -> Clip {
    let joined = edit(s.clone(), join(from, to));
    assert_eq!(heard(&joined, ticks), heard(s, ticks));
    Clip::clone(joined.project.clip(ClipId(2)).unwrap().1)
}

fn on(at: u32, pitch: u8) -> (u32, EventKind) {
    (at, EventKind::NoteOn { pitch, vel: 100 })
}

#[test]
fn a_join_keeps_what_chance_and_conditions_played_on_each_pass() {
    let s = song(
        json!([
            { "start": 0, "len": 240, "pitch": 40, "prob": 0.5 },
            { "start": 960, "len": 240, "pitch": 41, "prob": 0.5 },
            { "start": 1920, "len": 240, "pitch": 42, "prob": 0.5 },
            { "start": 2880, "len": 240, "pitch": 43, "prob": 0.5, "cond": { "a": 1, "b": 3 } },
            { "start": 480, "len": 240, "pitch": 44, "cond": { "a": 2, "b": 3 } },
        ]),
        // The second placement enters its clip half way: its passes count on.
        json!([
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 7680 },
            { "cmd": "place_clip", "clip": 1, "start": 7680, "len": 7680, "offset": 1920 },
        ]),
    );
    let chances = heard(&s, 16000)
        .into_iter()
        .filter(|(_, e)| matches!(e, EventKind::NoteOn { pitch: 40..=42, .. }))
        .count();
    assert!(
        (1..12).contains(&chances),
        "some of 12 chances play: {chances}"
    );
    let clip = joined_alike(&s, 0, 7680, 16000);
    // What played is decided: every note of the joined clip plays.
    assert!(
        clip.notes
            .iter()
            .all(|n| n.prob == 1.0 && n.cond == Cond::ALWAYS)
    );
}

#[test]
fn a_join_keeps_the_repeats_a_placement_cuts_or_enters_late() {
    let s = song(
        json!([
            { "start": 0, "len": 480, "pitch": 42, "ratchet": 4 },
            { "start": 1920, "len": 960, "pitch": 46, "ratchet": 2 },
        ]),
        json!([
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 240 },
            { "cmd": "place_clip", "clip": 1, "start": 3840, "len": 3840, "offset": 120 },
        ]),
    );
    let before = heard(&s, 8000);
    for at in [0, 120, 3840, 3960, 4080, 7560] {
        assert!(before.contains(&on(at, 42)), "{at}: {before:?}");
    }
    assert!(!before.contains(&on(60, 42)) && !before.contains(&on(180, 42)));
    let clip = joined_alike(&s, 0, 3840, 8000);
    // A roll that plays whole stays one note.
    assert!(
        clip.notes
            .iter()
            .any(|n| (n.start, n.pitch, n.ratchet) == (5640, 46, 2))
    );
    // A roll whose repeats fall between ticks cannot be cut alike in one clip.
    let fine = song(
        json!([{ "start": 0, "len": 100, "pitch": 42, "ratchet": 3 }]),
        json!([
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 50 },
            { "cmd": "place_clip", "clip": 1, "start": 3840, "len": 3840 },
        ]),
    );
    let why = refusal(&fine, Author::User, join(0, 3840));
    assert!(why.contains("note 1 of clip 1 at tick 0"), "{why}");
    assert!(
        why.contains("between ticks") && !why.contains("swing"),
        "{why}"
    );
}

#[test]
fn a_roll_between_ticks_joins_from_any_tick_without_swing() {
    // Sevenths of 240 ticks: the same repeat, summed from another tick,
    // may differ in the last bit of its position, never in its frame.
    let s = song(
        json!([{ "start": 0, "len": 240, "pitch": 42, "ratchet": 7 }]),
        json!([
            { "cmd": "place_clip", "clip": 1, "start": 1920, "len": 1920 },
            { "cmd": "place_clip", "clip": 1, "start": 3840, "len": 3840 },
        ]),
    );
    let clip = joined_alike(&s, 1920, 3840, 8000);
    let rolls: Vec<(u32, u8)> = clip.notes.iter().map(|n| (n.start, n.ratchet)).collect();
    assert_eq!(rolls, [(0, 7), (1920, 7)]);
}

#[test]
fn a_join_keeps_the_swing_or_refuses_to_move_it() {
    let notes = json!([
        { "start": 0, "len": 240, "pitch": 40 },
        { "start": 240, "len": 480, "pitch": 41 },
        { "start": 3600, "len": 480, "pitch": 42 },
    ]);
    // Placed on the clip's eighths, the swung notes keep their places, and
    // those the placement's end cuts (42 swung to 3660, 40 at 3840) their ends.
    let s = song(
        notes.clone(),
        json!([
            { "cmd": "set_swing", "swing": 0.5 },
            { "cmd": "place_clip", "clip": 1, "start": 0, "len": 3960 },
            { "cmd": "place_clip", "clip": 1, "start": 7680, "len": 1920 },
        ]),
    );
    assert!(heard(&s, 10000).contains(&on(300, 41)));
    joined_alike(&s, 0, 7680, 10000);
    // Launched on an off-beat sixteenth, a clip swings on another grid than
    // the joined clip would; without swing it joins.
    let off = |swing: f32| {
        song(
            notes.clone(),
            json!([
                { "cmd": "set_swing", "swing": swing },
                { "cmd": "place_clip", "clip": 1, "start": 0, "len": 240 },
                { "cmd": "place_clip", "clip": 1, "start": 240, "len": 3840 },
            ]),
        )
    };
    let why = refusal(&off(0.5), Author::User, join(0, 240));
    assert!(why.contains("note 1 of clip 1 at tick 240"), "{why}");
    assert!(why.contains("on another grid"), "{why}");
    joined_alike(&off(0.0), 0, 240, 5000);
    // A swung roll the placement cuts stays a shorter roll from the same
    // start; a repeat entered late would be swung as a note of its own.
    let roll = |late: u32| {
        song(
            json!([{ "start": 240, "len": 480, "pitch": 43, "ratchet": 4 }]),
            json!([
                { "cmd": "set_swing", "swing": 0.5 },
                { "cmd": "place_clip", "clip": 1, "start": 0, "len": 600 },
                { "cmd": "place_clip", "clip": 1, "start": 3840 + late, "len": 3000,
                  "offset": late },
            ]),
        )
    };
    let clip = joined_alike(&roll(0), 0, 3840, 8000);
    let rolls: Vec<(u32, u32, u8)> = clip
        .notes
        .iter()
        .map(|n| (n.start, n.len, n.ratchet))
        .collect();
    assert_eq!(rolls, [(240, 360, 3), (4080, 480, 4)]);
    let why = refusal(&roll(400), Author::User, join(0, 4240));
    assert!(why.contains("note 1 of clip 1 at tick 4260"), "{why}");
    assert!(why.contains("a repeat would be swung on its own"), "{why}");
}

#[test]
fn a_join_refuses_to_drop_a_clips_automation() {
    let s = edit(
        song(
            json!([{ "start": 0, "len": 240, "pitch": 40 }]),
            json!([{ "cmd": "place_clip", "clip": 1, "start": 0, "len": 3840 }]),
        ),
        json!([{ "cmd": "set_automation", "clip": 1, "target": { "id": 7 },
                 "points": [{ "tick": 0, "value": 0.0 }, { "tick": 3000, "value": 1.0 }] }]),
    );
    assert_eq!(
        refusal(&s, Author::User, join(0, 0)),
        "joining would drop the automation of clip 1"
    );
}
