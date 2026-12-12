//! The Producer and the project as the agent scenarios use them: asking,
//! the voice, and the billed tier's model.

use std::path::Path;

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::report;

/// Ticks in a bar of 4/4 (960 a quarter).
pub const BAR: u64 = 3840;

/// Asks the Producer `request` on the new window's ask line: Shift+Enter
/// always asks, whatever the words. Shift stays down across the frames
/// that see the Return.
pub fn ask_next(app: &App, request: &str) {
    app.click(&app.by_id("ask.input"));
    app.type_text(request);
    let shift = app.hold("shift");
    app.key("Return");
    drop(shift);
    // The line keeps the focus, and the window's keys need it free.
    app.key("Escape");
}

/// `GET /api/project`.
pub fn view(app: &App) -> Value {
    let (status, body) = app.get("/api/project");
    assert_eq!(status, 200, "GET /api/project: {body}");
    body
}

/// The project without its revision, for comparing.
pub fn project(app: &App) -> Value {
    let mut project = view(app)["project"].clone();
    project["rev"] = Value::Null;
    project
}

pub fn rev(app: &App) -> u64 {
    view(app)["project"]["rev"].as_u64().expect("a revision")
}

pub fn tempo(app: &App) -> Option<f64> {
    view(app)["project"]["tempo"]["bpm"].as_f64()
}

/// The log's entries after revision `rev`.
pub fn log_since(app: &App, rev: u64) -> Vec<Value> {
    let (status, body) = app.get(&format!("/api/log?since={rev}"));
    assert_eq!(status, 200, "GET /api/log: {body}");
    body.as_array().cloned().unwrap_or_default()
}

/// One transaction of `cmds` from the API, and what it created.
pub fn submit(app: &App, cmds: Value) -> Vec<Value> {
    let (status, body) = app.post("/api/cmd", json!({ "label": "Set up", "cmds": cmds }));
    assert_eq!(status, 200, "POST /api/cmd: {body}");
    body["created"].as_array().cloned().unwrap_or_default()
}

/// The master's level now and the highest since the last reset.
pub fn master(app: &App) -> Option<(f64, f64)> {
    let (_, meters) = app.get("/api/meters");
    let strip = meters["strips"]
        .as_array()?
        .iter()
        .find(|s| s["strip"]["kind"] == "master")?
        .clone();
    let loudest = |side: &Value| Some(side[0].as_f64()?.max(side[1].as_f64()?));
    Some((loudest(&strip["level"])?, loudest(&strip["held"])?))
}

/// Waits until the master has sounded and then been quiet for a while (a
/// peak falls 20 dB a second): what it played is over.
pub fn until_sounded_and_quiet(app: &App, what: &str, secs: f64) {
    app.until(&format!("{what} on the output"), secs, |a| {
        master(a).filter(|&(_, held)| held > 0.01).map(|_| ())
    });
    app.until(&format!("{what} to end"), 60.0, |a| {
        master(a)
            .filter(|&(level, held)| level < held * 0.05)
            .map(|_| ())
    });
}

/// The checkout's `config.json`, as the app is given it.
fn config() -> Value {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(repo.join("config.json")).expect("config.json"))
        .expect("config.json is JSON")
}

/// Chooses a configured voice other than the first, which the card offers
/// when none is chosen, on the Producer's card in the band rail and lets
/// it speak; then waits for a later frame in which that voice is the one
/// in use.
pub fn choose_voice(app: &App) {
    let config = config();
    let voice = config["tts_voices"][1]
        .as_str()
        .expect("a second configured voice");
    app.expand_rail("band");
    app.click(&app.by_id("band.producer.settings"));
    app.click(&app.by_id("band.producer.voice"));
    app.click(&app.by_id(&format!("band.producer.voice.{voice}")));
    app.click(&app.by_id("band.producer.speaks"));
    let chosen = app.tree().frame;
    app.until("the chosen voice in use", 5.0, |a| {
        let tree = a.tree();
        (tree.frame > chosen
            && tree.by_id("band.producer.speaks")?.toggled == Some(true)
            && tree.by_id("band.producer.voice")?.value.as_deref() == Some(voice))
        .then_some(())
    });
}

/// A real model for every agent, the configured Producer's, with a
/// spending limit of `budget` dollars.  The billed scenarios run in a
/// process each; their limits add up to $0.50.
pub fn billed(budget: f64) -> Opts {
    let config = config();
    let model = config["roles"]["producer"]
        .as_str()
        .expect("a Producer model");
    Opts {
        model: Some(model.into()),
        budget,
        ..Opts::default()
    }
}

/// The model the top bar reports for the Producer's last turn (before any
/// turn it names the configured one, which does not count) and what the
/// session has spent, in dollars.
fn turn_model(app: &App) -> (String, f64) {
    app.until("the model a turn ran on and the spend", 10.0, |a| {
        let tree = a.tree();
        let model = tree.by_id("spend.model")?;
        (model.value.as_deref() == Some("reported")).then_some(())?;
        let spent = report::spent_usd(tree.by_id("spend.session")?.name()?)?;
        Some((model.label.clone()?, spent))
    })
}

/// After a successful turn: the top bar names the real model that turn ran
/// on, not a stand-in, and the session has spent something.
pub fn assert_real_model(app: &App) {
    let (model, spent) = turn_model(app);
    assert!(
        !["mock", "script"].contains(&model.as_str()) && spent > 0.0,
        "the Producer ran on {model:?} for ${spent}"
    );
}

/// After a successful turn on the scripted stand-in: the top bar names it,
/// and nothing was spent.
pub fn assert_stand_in(app: &App) {
    assert_eq!(turn_model(app), ("script".to_string(), 0.0));
}
