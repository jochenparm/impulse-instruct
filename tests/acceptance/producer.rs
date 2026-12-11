//! The Producer's panel and the project as the agent scenarios use them:
//! asking, what the panel shows, and the billed tier's model.

use std::path::Path;

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::report;
use crate::tree::Node;

/// Ticks in a bar of 4/4 (960 a quarter).
pub const BAR: u64 = 3840;

/// Asks the Producer `request` in its field and presses Send.
pub fn ask(app: &App, request: &str) {
    let field = app.until("the Producer's field", 10.0, |a| {
        let tree = a.tree();
        let (x, y) = tree.find("Send")?.center()?;
        let away = |n: &&Node| {
            n.center()
                .map_or(f64::MAX, |(nx, ny)| (nx - x).hypot(ny - y))
        };
        tree.all(|n| n.role == "TextInput")
            .into_iter()
            .min_by(|a, b| away(a).total_cmp(&away(b)))
            .cloned()
    });
    app.click(&field);
    app.type_text(request);
    app.click(&app.find("Send"));
    // The field keeps the focus, and the window's keys need it free.
    app.key("Escape");
}

/// Asks the Producer `request` on the new window's ask line: Shift+Enter
/// always asks, whatever the words.
pub fn ask_next(app: &App, request: &str) {
    app.click(&app.by_id("ask.input"));
    app.type_text(request);
    app.key("shift+Return");
    // The line keeps the focus, and the window's keys need it free.
    app.key("Escape");
}

/// Whether a line of the window contains `text`.
pub fn shows(app: &App, text: &str) -> bool {
    let tree = app.tree();
    let label = |n: &Node| n.role == "Label" && n.name().is_some_and(|l| l.contains(text));
    tree.nodes.iter().any(label)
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

/// Chooses the Producer's first voice on its card in the band rail and
/// lets it speak.
pub fn choose_voice(app: &App) {
    app.click(&app.by_id("band.producer.settings"));
    app.click(&app.by_id("band.producer.voice"));
    app.click(&app.by_id("band.producer.voice.marin"));
    app.click(&app.by_id("band.producer.speaks"));
    app.until("the chosen voice", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id("band.producer.speaks")?.toggled == Some(true)
            && tree.by_id("band.producer.voice")?.value.as_deref() == Some("marin"))
        .then_some(())
    });
}

/// A real model for every agent, the configured Producer's, with a
/// spending limit of `budget` dollars.  The billed scenarios run in a
/// process each; their limits add up to $0.50.
pub fn billed(budget: f64) -> Opts {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(repo.join("config.json")).expect("config.json"),
    )
    .expect("config.json is JSON");
    let model = config["roles"]["producer"]
        .as_str()
        .expect("a Producer model");
    Opts {
        model: Some(model.into()),
        budget,
        ..Opts::default()
    }
}

/// The top bar names a real model for the Producer's last turn, not a
/// stand-in, and shows what the session spent.
pub fn assert_real_model(app: &App) {
    let (model, spent) = app.until("the model's name and the spend", 10.0, |a| {
        let tree = a.tree();
        let model = tree.by_id("spend.model")?.name()?.to_owned();
        let spent = tree.by_id("spend.session")?.name()?.to_owned();
        Some((model, spent))
    });
    assert!(
        !["mock", "script"].contains(&model.as_str()) && report::spent_usd(&spent).is_some(),
        "the Producer ran on {model:?}, {spent:?}"
    );
}
