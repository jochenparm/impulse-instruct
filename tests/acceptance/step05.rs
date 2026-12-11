//! Step 5: a request typed on the new window's ask line lands while the
//! song plays, on the next bar line, as one undo step that Ctrl+Z in the
//! window takes back whole.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{
    BAR, ask_next, assert_real_model, assert_stand_in, billed, log_since, project, rev, submit,
    view,
};

/// The kick on every beat the script writes: start, length, pitch, velocity.
const KICKS: [(u64, u64, u64, u64); 4] = [
    (0, 240, 36, 110),
    (960, 240, 36, 110),
    (1920, 240, 36, 110),
    (2880, 240, 36, 110),
];

fn script() -> Value {
    let kicks: Vec<Value> = KICKS
        .iter()
        .map(|&(start, len, pitch, vel)| json!({ "start": start, "len": len, "pitch": pitch, "vel": vel }))
        .collect();
    json!({ "producer": [
        { "calls": [
            ["add_track", { "name": "Drums", "role": "drums" }],
            ["add_clip", { "track": 1, "bars": 1, "launch": true, "notes": kicks }],
        ] },
        { "text": "Four on the floor, from the next bar." },
        { "text": "The song plays on." },
    ] })
}

/// A clip's notes as (start, length, pitch, velocity), in order.
fn notes(clip: &Value) -> Vec<(u64, u64, u64, u64)> {
    let field = |n: &Value, f: &str| n[f].as_u64().unwrap_or(u64::MAX);
    let mut notes: Vec<_> = (clip["notes"].as_array().into_iter().flatten())
        .map(|n| {
            (
                field(n, "start"),
                field(n, "len"),
                field(n, "pitch"),
                field(n, "vel"),
            )
        })
        .collect();
    notes.sort_unstable();
    notes
}

/// Exactly what the script wrote: one drum track whose one clip holds the
/// four kicks and nothing else.
fn as_scripted(new: &[Value]) {
    let [drums] = new else {
        panic!("one new track, not {new:#?}")
    };
    assert_eq!(drums["role"], "drums", "{drums:#}");
    let [clip] = drums["clips"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        panic!("one clip, not {drums:#}")
    };
    assert_eq!(notes(clip), KICKS, "{clip:#}");
}

/// What a real model may write for a four-on-the-floor kick: a drum track
/// with a clip of at least four notes at one pitch.
fn a_kick(new: &[Value]) {
    let four_at_one_pitch = |clip: &Value| {
        let pitches: Vec<u64> = notes(clip).iter().map(|n| n.2).collect();
        pitches
            .iter()
            .any(|p| pitches.iter().filter(|q| *q == p).count() >= 4)
    };
    let kick = |t: &&Value| {
        t["role"] == "drums" && (t["clips"].as_array().into_iter().flatten()).any(four_at_one_pitch)
    };
    assert!(new.iter().any(|t| kick(&t)), "no kick in {new:#?}");
}

/// The scenario on any model; `secs` is how long its turn may take, and
/// `wrote` checks the tracks it added.
fn producer_turn(app: &App, request: &str, secs: f64, wrote: fn(&[Value])) {
    let made = submit(
        app,
        json!([{ "cmd": "add_track", "name": "Bass", "role": "bass" }]),
    );
    assert_eq!(made.len(), 1, "{made:?}");
    app.click(&app.by_id("transport.play"));
    app.until("the song to play", 5.0, |a| {
        view(a)["performance"]["playing"].as_bool().filter(|&p| p)
    });
    let (before, since) = (project(app), rev(app));
    let tracks = |a: &App| view(a)["project"]["tracks"].as_array().map(Vec::len);

    ask_next(app, request);
    app.until("the Producer's tracks", secs, |a| {
        tracks(a).filter(|&n| n > 1).map(|_| ())
    });
    let entries = log_since(app, since);
    assert_eq!(
        entries.len(),
        1,
        "one transaction for the turn: {entries:#?}"
    );
    assert_eq!(
        entries[0]["author"],
        json!({ "kind": "agent", "name": "Producer" })
    );
    let label = entries[0]["label"].as_str().unwrap_or_default();
    assert!(label.starts_with("Producer: "), "{label}");
    let now = view(app);
    assert_eq!(now["undo"].as_str(), Some(label), "one undo step");
    let new = &now["project"]["tracks"].as_array().unwrap()[1..];
    wrote(new);
    // Applied where it lands: a clip it launched starts on that bar line.
    let launched: Vec<u64> = new
        .iter()
        .filter_map(|t| now["performance"]["active"][t["id"].to_string()]["launch"].as_u64())
        .collect();
    assert!(!launched.is_empty(), "nothing of it plays: {now:#}");
    for tick in launched {
        assert!(
            tick > 0 && tick.is_multiple_of(BAR),
            "launched at tick {tick}, not on a bar line"
        );
    }

    app.key("ctrl+z");
    app.until("the turn undone", 10.0, |a| {
        (project(a) == before).then_some(())
    });
}

#[test]
#[ignore = "drives the next shell on a virtual display: scripts/acceptance.sh"]
fn ci_05_producer() {
    let app = App::start(Opts {
        ui: "next",
        script: Some(script()),
        ..Opts::default()
    });
    producer_turn(
        &app,
        "add a drum track with a four-on-the-floor kick",
        20.0,
        as_scripted,
    );
    assert_stand_in(&app);

    // Words that name a command go to the Producer all the same.
    let since = rev(&app);
    ask_next(&app, "stop");
    app.until("the Producer's answer", 20.0, |a| {
        let status = a.tree().by_id("ask.status")?.name()?.to_owned();
        (status == "The song plays on.").then_some(())
    });
    assert_eq!(view(&app)["performance"]["playing"], true, "stop ran");
    assert!(log_since(&app, since).is_empty(), "a step landed");
}

#[test]
#[ignore = "bills a real Producer turn: scripts/acceptance.sh --billed"]
fn billed_05_producer() {
    let app = App::start(Opts {
        ui: "next",
        ..billed(0.12)
    });
    producer_turn(
        &app,
        "Add a drum track with a four-on-the-floor kick and launch it.",
        180.0,
        a_kick,
    );
    assert_real_model(&app);
}
