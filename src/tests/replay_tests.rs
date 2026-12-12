// ─── tests/replay_tests.rs ───────────────────────────────────────────────────
// While a bar-line change is prepared, both projects number what is made
// alike, so an immediate edit by id reaches the same object on both sides,
// and an id only the queued change made names nothing in the sounding one.

use std::time::Duration;

use serde_json::json;

use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::conductor::{Handle, number_alike, spawn};
use crate::model::{BusId, ClipId, Project, TrackId};

const WAIT: Duration = Duration::from_secs(2);

fn tx(at: At, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author: Author::User,
        label: "test".into(),
        at,
        cmds,
    }
}

fn add(name: &str) -> Command {
    Command::AddTrack {
        name: name.into(),
        role: None,
    }
}

fn bus(name: &str) -> Command {
    Command::AddBus { name: name.into() }
}

fn gain(track: u32, gain: f32) -> Command {
    Command::SetMix {
        track: TrackId(track),
        gain: Some(gain),
        pan: None,
        mute: None,
        solo: None,
    }
}

fn notes(pitches: &[u8]) -> Command {
    let notes: Vec<_> = pitches
        .iter()
        .map(|pitch| json!({ "start": 0, "len": 240, "pitch": pitch }))
        .collect();
    serde_json::from_value(json!({ "cmd": "add_notes", "clip": 1, "notes": notes })).unwrap()
}

fn named(project: &Project, name: &str) -> Option<(TrackId, f32)> {
    let t = project.tracks.iter().find(|t| t.name == name)?;
    Some((t.id, t.mix.gain))
}

#[test]
fn numbering_alike_raises_the_counters_the_prepared_project_is_ahead_in() {
    let clip = serde_json::from_value(json!({ "cmd": "add_clip", "track": 0 })).unwrap();
    let base = apply_tx(Session::default(), &tx(At::Now, vec![add("Keys"), clip]), 0)
        .unwrap()
        .session;
    let prepared = apply_tx(
        base.clone(),
        &tx(At::Now, vec![add("Pad"), notes(&[60])]),
        0,
    )
    .unwrap()
    .session;
    let alike = number_alike(base.clone(), &prepared.project);
    assert_eq!(alike.project.next_id, prepared.project.next_id);
    let next_note = |p: &Project| p.clip(ClipId(1)).unwrap().1.next_note;
    assert_eq!(next_note(&alike.project), next_note(&prepared.project));
    assert!(next_note(&base.project) < next_note(&alike.project));
    // Never lowered: a sounding project ahead stays where it is.
    assert_eq!(number_alike(prepared.clone(), &base.project), prepared);
}

// ─── through the conductor ───────────────────────────────────────────────────

fn submit(h: &Handle, at: At, cmds: Vec<Command>) {
    h.submit(tx(at, cmds)).recv_timeout(WAIT).unwrap().unwrap();
}

/// Playing just before the bar at 3840, where `scheduled` lands (so it is
/// in the prepared project only), then `now` at once.
fn switch(setup: Vec<Command>, scheduled: Command, now: Command) -> Handle {
    let (h, _ports, _) = spawn(Session::default(), Box::new(|_| true));
    submit(&h, At::Now, [setup, vec![Command::Play]].concat());
    h.shared().clock.set(true, 3648.0);
    let landed = h.submit(tx(At::NextBar, vec![scheduled]));
    assert_eq!(
        landed.recv_timeout(WAIT).unwrap().unwrap().landing_bar,
        Some(3840)
    );
    submit(&h, At::Now, vec![now]);
    h
}

fn sides(h: &Handle) -> [Project; 2] {
    let view = h.view();
    [3648.0, 3840.0].map(|tick| view.project_at(tick).clone())
}

#[test]
fn a_bus_edit_by_id_reaches_the_same_bus_before_and_after_the_bar() {
    let h = switch(vec![add("Drums")], bus("Scheduled"), bus("Return"));
    let mix = |bus, pan, gain| Command::SetBusMix {
        bus: BusId(bus),
        gain,
        pan,
        mute: None,
    };
    // Scheduled is 1 and Return 2, as the API shows the prepared project.
    submit(&h, At::Now, vec![mix(1, Some(-1.0), None)]);
    submit(&h, At::Now, vec![mix(2, None, Some(0.5))]);
    let [sounding, prepared] = sides(&h);
    let shown = |p: &Project, name: &str| {
        let b = p.buses.iter().find(|b| b.name == name).unwrap();
        (b.id, b.mix.pan, b.mix.gain)
    };
    assert_eq!(shown(&sounding, "Return"), (BusId(2), 0.0, 0.5));
    assert_eq!(shown(&prepared, "Return"), (BusId(2), 0.0, 0.5));
    assert_eq!(shown(&prepared, "Scheduled"), (BusId(1), -1.0, 1.0));
    assert!(sounding.bus(BusId(1)).is_none());
}

#[test]
fn a_track_edit_by_id_reaches_the_same_track_before_and_after_the_bar() {
    let h = switch(
        vec![add("Drums"), add("Bass")],
        add("Scheduled"),
        add("Now"),
    );
    // Scheduled is 2 and Now 3.
    submit(&h, At::Now, vec![gain(2, 0.25)]);
    submit(&h, At::Now, vec![gain(3, 0.5), gain(0, 0.75)]);
    let [sounding, prepared] = sides(&h);
    assert_eq!(named(&sounding, "Now"), Some((TrackId(3), 0.5)));
    assert_eq!(named(&sounding, "Drums"), Some((TrackId(0), 0.75)));
    assert_eq!(named(&sounding, "Scheduled"), None);
    assert_eq!(named(&prepared, "Scheduled"), Some((TrackId(2), 0.25)));
    assert_eq!(named(&prepared, "Now"), Some((TrackId(3), 0.5)));

    // Naming Scheduled, the whole edit is heard from the bar line on.
    submit(&h, At::Now, vec![gain(2, 0.1), gain(0, 0.2)]);
    let [sounding, prepared] = sides(&h);
    assert_eq!(named(&sounding, "Drums"), Some((TrackId(0), 0.75)));
    assert_eq!(named(&prepared, "Drums"), Some((TrackId(0), 0.2)));
}

#[test]
fn removing_a_track_by_id_removes_the_same_track_on_each_side() {
    let h = switch(
        vec![add("Drums"), add("Bass")],
        add("Scheduled"),
        add("Now"),
    );
    let remove = |track| Command::RemoveTrack {
        track: TrackId(track),
    };
    submit(&h, At::Now, vec![remove(2)]);
    let [sounding, prepared] = sides(&h);
    assert_eq!(named(&sounding, "Now"), Some((TrackId(3), 1.0)));
    assert_eq!(named(&prepared, "Scheduled"), None);
    submit(&h, At::Now, vec![remove(3)]);
    let [sounding, prepared] = sides(&h);
    assert_eq!(named(&sounding, "Now"), None);
    assert_eq!(named(&prepared, "Now"), None);
    assert_eq!(sounding.tracks.len(), 2);
}

#[test]
fn removing_a_note_by_id_keeps_the_note_added_now() {
    let clip = json!({ "cmd": "add_clip", "track": 0,
                       "notes": [{ "start": 0, "len": 240, "pitch": 60 }] });
    let clip = serde_json::from_value(clip).unwrap();
    // 72 is note 2 in the prepared project; 64 is note 3 on both sides.
    let h = switch(vec![add("Keys"), clip], notes(&[72]), notes(&[64]));
    let remove = json!({ "cmd": "remove_notes", "clip": 1, "ids": [2] });
    submit(&h, At::Now, vec![serde_json::from_value(remove).unwrap()]);
    let pitches = |p: &Project| {
        let notes = &p.clip(ClipId(1)).unwrap().1.notes;
        notes.iter().map(|n| (n.id, n.pitch)).collect::<Vec<_>>()
    };
    let [sounding, prepared] = sides(&h);
    assert_eq!(pitches(&sounding), [(1, 60), (3, 64)]);
    assert_eq!(pitches(&prepared), [(1, 60), (3, 64)]);
}

#[test]
fn a_change_queued_for_the_bar_keeps_the_ids_it_was_given() {
    let h = switch(vec![add("Drums")], bus("Scheduled"), bus("Return"));
    // Queued now, it lands at once on the prepared project, under the ids the
    // client saw there; the sounding project is not touched.
    let pan = |bus, pan| Command::SetBusMix {
        bus: BusId(bus),
        gain: None,
        pan: Some(pan),
        mute: None,
    };
    let landed = h.submit(tx(At::NextBar, vec![pan(1, 0.5), pan(2, -0.5)]));
    assert_eq!(
        landed.recv_timeout(WAIT).unwrap().unwrap().landing_bar,
        Some(3840)
    );
    let [sounding, prepared] = sides(&h);
    let pan = |p: &Project, name: &str| {
        let b = p.buses.iter().find(|b| b.name == name).unwrap();
        (b.id, b.mix.pan)
    };
    assert_eq!(pan(&prepared, "Scheduled"), (BusId(1), 0.5));
    assert_eq!(pan(&prepared, "Return"), (BusId(2), -0.5));
    assert_eq!(pan(&sounding, "Return"), (BusId(2), 0.0));
}

#[test]
fn a_note_removed_from_a_joined_clip_is_the_same_note_on_both_sides() {
    let cmd = |v: serde_json::Value| -> Command { serde_json::from_value(v).unwrap() };
    let clip = cmd(json!({ "cmd": "add_clip", "track": 0, "notes": [
        { "start": 0, "len": 240, "pitch": 60 },
        { "start": 960, "len": 240, "pitch": 62 },
        { "start": 1920, "len": 240, "pitch": 64 },
    ] }));
    let place = cmd(json!({ "cmd": "place_clip", "clip": 1, "start": 0, "len": 3840 }));
    // 62 leaves at the bar; the join numbers what each side holds from 1.
    let h = switch(
        vec![add("Keys"), clip, place],
        cmd(json!({ "cmd": "remove_notes", "clip": 1, "ids": [2] })),
        cmd(json!({ "cmd": "join_placements", "track": 0, "from": 0, "to": 0 })),
    );
    let joined = |p: &Project| {
        let (_, clip) = p.clip(ClipId(2))?;
        Some(
            clip.notes
                .iter()
                .map(|n| (n.id, n.pitch))
                .collect::<Vec<_>>(),
        )
    };
    // The window shows the prepared project, where 64 is note 2.
    assert_eq!(joined(&sides(&h)[1]), Some(vec![(1, 60), (2, 64)]));
    submit(
        &h,
        At::Now,
        vec![cmd(json!({ "cmd": "remove_notes", "clip": 2, "ids": [2] }))],
    );
    let [sounding, prepared] = sides(&h);
    assert_eq!(joined(&prepared), Some(vec![(1, 60)]));
    // Until the bar, what plays loses the same 64, or holds no joined clip yet.
    let pitches = joined(&sounding).map(|notes| notes.iter().map(|n| n.1).collect::<Vec<_>>());
    assert!(
        matches!(pitches.as_deref(), None | Some([60, 62])),
        "{pitches:?}"
    );
}
