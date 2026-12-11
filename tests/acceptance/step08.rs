//! Step 8: projects by name. An edited project, named and checkpointed, left
//! for a new one and opened again sounds as it did, checkpoint and all; a
//! restart reopens it, and an edit survives an interrupted exit.

use serde_json::{Value, json};

use crate::app::{App, Opts, SINE, Signal};
use crate::producer::{submit, tempo, view};
use crate::sound;

const NAME: &str = "Song";
const CHECKPOINT: &str = "Octave up";

fn current(app: &App) -> Value {
    app.get("/api/projects").1["current"].clone()
}

fn tracks(app: &App) -> usize {
    view(app)["project"]["tracks"]
        .as_array()
        .map_or(0, Vec::len)
}

/// The new project's contents and its ready Project menu must share a frame
/// before the next shortcut or playback click can belong to that project.
fn window_shows(app: &App, role: &str, name: &str) -> bool {
    let tree = app.tree();
    let visible = |role: &str, name: &str| {
        tree.nodes.iter().any(|node| {
            node.role == role
                && node.name() == Some(name)
                && node.bounds.is_some()
                && !node.disabled
        })
    };
    visible(role, name) && visible("Button", "Project")
}

/// Waits until `plugin` (a key) runs.
fn runs(app: &App, plugin: &str) {
    app.until(&format!("{plugin} to run"), 60.0, |a| {
        let (_, engine) = a.get("/api/engine");
        let strips = engine["strips"].as_array()?.clone();
        strips
            .iter()
            .any(|s| s["plugin"] == plugin && s["state"] == "running")
            .then_some(())
    });
}

/// Launches the project's clip and plays; what the output plays then, in Hz.
fn pitch(app: &App) -> f32 {
    let clip = view(app)["project"]["tracks"][0]["clips"][0]["id"].clone();
    submit(app, json!([{ "cmd": "launch_clip", "clip": clip }]));
    app.click(&app.find("PLAY"));
    app.until("the song to play", 5.0, |a| {
        view(a)["performance"]["playing"].as_bool().filter(|&p| p)
    });
    let samples = app.record_sink(1.0);
    app.click(&app.find("STOP"));
    let peak = sound::peak(&samples);
    assert!(peak > 0.01, "the output is silent (peak {peak})");
    sound::pitch_hz(&samples, sound::RATE).expect("a pitch on the output")
}

/// The project flow for the instrument `plugin`, whose parameter `octave`
/// picks, spanning `octaves`, is raised by one: A4 sounds as A5.
fn projects(app: &App, plugin: &str, octave: impl Fn(&Value) -> bool, octaves: u8) {
    let a4 = json!({ "start": 0, "len": 3840, "pitch": 69, "vel": 100 });
    submit(
        app,
        json!([
            { "cmd": "add_track", "name": "Lead" },
            { "cmd": "set_instrument", "track": 0, "plugin": plugin },
            { "cmd": "add_clip", "track": 0, "bars": 1, "launch": true, "notes": [a4] },
        ]),
    );
    runs(app, plugin);
    let (_, params) = app.get("/api/engine/params?track=0");
    let param = params
        .as_array()
        .and_then(|p| p.iter().find(|p| octave(p)))
        .unwrap_or_else(|| panic!("no octave parameter in {params}"))
        .clone();
    let number = |field: &str| param[field].as_f64().expect("a number");
    let step = (number("max") - number("min")) / f64::from(octaves);
    let raised = json!({ "cmd": "set_param", "track": 0, "plugin": plugin,
                         "id": param["id"], "value": number("value") + step });
    submit(app, json!([raised]));
    let a5 = |hz: f32, when: &str| assert!((hz - 880.0).abs() < 8.8, "{when}: {hz} Hz, not A5");

    let (status, body) = app.post("/api/projects/rename", json!({ "name": NAME }));
    assert_eq!(status, 200, "{body}");
    let (status, body) = app.post("/api/projects/checkpoint", json!({ "name": CHECKPOINT }));
    assert_eq!(status, 200, "{body}");
    assert_eq!(current(app)["checkpoints"], json!([CHECKPOINT]));

    let (status, body) = app.post("/api/projects/new", json!({}));
    assert_eq!(status, 200, "{body}");
    app.until("a new project", 10.0, |a| {
        (tracks(a) == 0
            && current(a)["name"] == body["name"]
            && body["name"] != NAME
            && window_shows(a, "Label", "Add a track to start a clip."))
        .then_some(())
    });

    let (status, body) = app.post("/api/projects/open", json!({ "name": NAME }));
    assert_eq!(status, 200, "{body}");
    app.until("the project opened", 10.0, |a| {
        (tracks(a) == 1 && current(a)["name"] == NAME && window_shows(a, "Button", "Lead"))
            .then_some(())
    });
    assert_eq!(current(app)["checkpoints"], json!([CHECKPOINT]));
    runs(app, plugin);
    a5(pitch(app), "opened");

    // The session as it was comes back at the next start.
    app.restart();
    app.until("the project reopened", 10.0, |a| {
        (tracks(a) == 1 && current(a)["name"] == NAME && window_shows(a, "Button", "Lead"))
            .then_some(())
    });
    runs(app, plugin);
    a5(pitch(app), "restarted");
    let (status, body) = app.post("/api/cmd", json!({ "cmd": "set_tempo", "bpm": 101.0 }));
    assert_eq!(status, 200, "{body}");
    assert_eq!(app.stop(Signal::INT).code(), Some(130));
    app.restart();
    app.until("the edit kept in the project", 10.0, |a| {
        (tempo(a) == Some(101.0) && window_shows(a, "Button", "Lead")).then_some(())
    });
    assert_eq!(current(app)["name"], NAME);
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_08_projects() {
    let app = App::start(Opts {
        ui: "classic",
        ..Opts::default()
    });
    // -2 to 2.
    projects(&app, SINE, |p| p["name"] == "octave", 4);
}
