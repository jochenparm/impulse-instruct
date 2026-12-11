//! Step 5: a request typed to the Producer lands while the song plays, on
//! the next bar line, as one undo step that Ctrl+Z in the window takes
//! back whole.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{BAR, ask, assert_real_model, billed, log_since, project, rev, submit, view};

fn script() -> Value {
    let kicks: Vec<Value> = (0..4)
        .map(|beat| json!({ "start": beat * 960, "len": 240, "pitch": 36, "vel": 110 }))
        .collect();
    json!({ "producer": [
        { "calls": [
            ["add_track", { "name": "Drums", "role": "drums" }],
            ["add_clip", { "track": 1, "bars": 1, "launch": true, "notes": kicks }],
        ] },
        { "text": "Four on the floor, from the next bar." },
    ] })
}

/// The scenario on any model; `secs` is how long its turn may take.
fn producer_turn(app: &App, request: &str, secs: f64) {
    let made = submit(
        app,
        json!([{ "cmd": "add_track", "name": "Bass", "role": "bass" }]),
    );
    assert_eq!(made.len(), 1, "{made:?}");
    app.click(&app.find("PLAY"));
    app.until("the song to play", 5.0, |a| {
        view(a)["performance"]["playing"].as_bool().filter(|&p| p)
    });
    let (before, since) = (project(app), rev(app));
    let tracks = |a: &App| view(a)["project"]["tracks"].as_array().map(Vec::len);

    ask(app, request);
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
    let new: Vec<&Value> = now["project"]["tracks"].as_array().unwrap()[1..]
        .iter()
        .collect();
    let notes = |t: &&Value| {
        t["clips"].as_array().is_some_and(|c| {
            c.iter()
                .any(|c| c["notes"].as_array().is_some_and(|n| !n.is_empty()))
        })
    };
    assert!(new.iter().any(notes), "no notes in {new:#?}");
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
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_05_producer() {
    let app = App::start(Opts {
        script: Some(script()),
        ..Opts::default()
    });
    producer_turn(&app, "add a drum track with a four-on-the-floor kick", 20.0);
}

#[test]
#[ignore = "bills a real Producer turn: scripts/acceptance.sh --billed"]
fn billed_05_producer() {
    let app = App::start(billed(0.12));
    producer_turn(
        &app,
        "Add a drum track with a four-on-the-floor kick and launch it.",
        180.0,
    );
    assert_real_model(&app);
}
