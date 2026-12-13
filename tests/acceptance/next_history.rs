//! The history strip's branches: a fork marker after the step other lines
//! leave from, its menu, the checkpoint flag and every line in the history
//! menu; an instrument's parameter following undo and redo.
use serde_json::{Value, json};

use crate::app::{App, Opts, SINE, Signal};
use crate::tree::Node;
use crate::window::command;

fn history(app: &App) -> Value {
    app.get("/api/history").1
}

/// The project without its revision, which every move bumps.
fn state(app: &App) -> Value {
    let mut project = app.get("/api/project").1["project"].take();
    project["rev"].take();
    project
}

fn steps(history: &Value) -> &Vec<Value> {
    history["steps"].as_array().expect("steps")
}

/// The id of the only step that has another line.
fn fork(history: &Value) -> Option<u64> {
    let forks: Vec<_> = steps(history)
        .iter()
        .filter(|s| s["branches"] == 1)
        .collect();
    (forks.len() == 1).then(|| forks[0]["id"].as_u64().unwrap())
}

/// The leaf of the line that is not the current one.
fn other_leaf(history: &Value) -> u64 {
    let steps = steps(history);
    let leaf = |s: &&Value| !steps.iter().any(|c| c["parent"] == s["id"]);
    let leaf = steps.iter().find(|s| s["on_line"] == false && leaf(s));
    leaf.expect("a second line")["id"].as_u64().unwrap()
}

/// A shown control by id, once it is there.
fn shown(app: &App, what: &str, id: &str) -> Node {
    app.until(what, 5.0, |app| {
        app.tree().by_id(id).filter(|n| n.bounds.is_some()).cloned()
    })
}

/// Three tempo edits, two undone, then another one: the project at the
/// third edit, now on the other line.
fn branch(app: &App) -> Value {
    for bpm in [90, 100, 110] {
        command(app, json!({"cmd": "set_tempo", "bpm": bpm}));
    }
    let third = state(app);
    for _ in 0..2 {
        assert_eq!(app.post("/api/undo", json!({})).0, 200);
    }
    command(app, json!({"cmd": "set_tempo", "bpm": 130}));
    third
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_history_branch() {
    let app = App::start(Opts::default());
    let other_state = branch(&app);
    let tree = history(&app);
    let fork = fork(&tree).expect("one step with another line");
    let leaf = other_leaf(&tree);

    let marker = shown(&app, "the fork marker", &format!("history.branch.{fork}"));
    assert_eq!(marker.name(), Some("1 other line"));
    let (status, reply) = app.post("/api/projects/checkpoint", json!({"name": "Fast"}));
    assert_eq!(status, 200, "{reply}");
    let current = tree["current"].as_u64().unwrap();
    let flag = shown(
        &app,
        "the checkpoint flag",
        &format!("history.checkpoint.{current}"),
    );
    assert_eq!(flag.name(), Some("Checkpoint Fast"));

    // Every line in the history menu, grouped by where it leaves.
    app.click(&app.by_id("history.older"));
    shown(
        &app,
        "the other line in the history menu",
        &format!("history.line.{leaf}"),
    );
    app.key("Escape");
    app.until("the history menu to close", 5.0, |app| {
        app.tree()
            .by_id(&format!("history.line.{leaf}"))
            .is_none()
            .then_some(())
    });
    app.shot("branch");

    app.click(&app.by_id(&format!("history.branch.{fork}")));
    let entry = shown(
        &app,
        "the line in the marker's menu",
        &format!("history.line.{leaf}"),
    );
    app.click(&entry);
    app.until("the other line current", 5.0, |app| {
        (history(app)["current"] == leaf).then_some(())
    });
    assert_eq!(state(&app), other_state);
    // The line left behind is now the other one at the same step.
    let marker = shown(&app, "the fork marker", &format!("history.branch.{fork}"));
    assert_eq!(marker.name(), Some("1 other line"));
    app.shot("other-line");

    // At minimum width the current chip must leave room for both its own
    // markers even with a long label and another fork hidden to its left.
    command(
        &app,
        json!({"label": "M".repeat(28), "cmds": [{"cmd":"set_tempo","bpm":152}]}),
    );
    let wide = history(&app)["current"].as_u64().unwrap();
    let (status, reply) = app.post("/api/projects/checkpoint", json!({"name":"Wide"}));
    assert_eq!(status, 200, "{reply}");
    command(&app, json!({"cmd":"set_tempo","bpm":153}));
    let first = history(&app)["current"].as_u64().unwrap();
    assert_eq!(app.post("/api/undo", json!({})).0, 200);
    command(&app, json!({"cmd":"set_tempo","bpm":154}));
    assert_eq!(app.post("/api/undo", json!({})).0, 200);
    assert_eq!(history(&app)["current"], wide);
    app.resize(800, 500);
    let fork = app.until("the checkpointed fork at minimum width", 5.0, |app| {
        let tree = app.tree();
        let chip = tree.by_id(&format!("history.step.{wide}"))?;
        let flag = tree.by_id(&format!("history.checkpoint.{wide}"))?;
        let fork = tree.by_id(&format!("history.branch.{wide}"))?;
        let spend = tree.by_id("spend.session")?;
        tree.by_id("history.branch.earlier")?;
        assert!(chip.bounds?[2] <= flag.bounds?[0]);
        assert!(flag.bounds?[2] <= fork.bounds?[0]);
        assert!(
            fork.bounds?[2] < spend.bounds?[0],
            "fork {:?}, spend {:?}",
            fork.bounds,
            spend.bounds
        );
        Some(fork.clone())
    });
    app.shot("compact-fork");
    app.click(&fork);
    app.click(&app.by_id(&format!("history.line.{first}")));
    app.until(
        "the branch at the end of the compact strip opens",
        5.0,
        |app| (history(app)["current"] == first).then_some(()),
    );
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_history_sound() {
    let app = App::start(Opts::default());
    command(&app, json!({"cmd": "add_track", "name": "Lead"}));
    command(
        &app,
        json!({"cmd": "set_instrument", "track": 0, "plugin": SINE}),
    );
    // The helper's own value, read back from the running plugin.
    let gain = |app: &App| crate::step02::live_and_assumed(app, "gain");
    let (id, before, _) = app.until("the instrument's gain", 20.0, gain);
    let changed = if before > 0.5 { 0.25 } else { 0.75 };
    let set = json!({"cmd": "set_param", "track": 0, "plugin": SINE, "id": id, "value": changed});
    command(&app, set);
    let heard = |app: &App, value: f64| {
        gain(app)
            .filter(|p| crate::step02::same(p.1, value))
            .map(|_| ())
    };
    app.until("the new gain in the helper", 10.0, |app| {
        heard(app, changed)
    });
    assert_eq!(app.post("/api/undo", json!({})).0, 200);
    app.until("the gain back after undo", 10.0, |app| heard(app, before));
    assert_eq!(app.post("/api/redo", json!({})).0, 200);
    app.until("the new gain again after redo", 10.0, |app| {
        heard(app, changed)
    });
}

#[test]
#[ignore = "opens a native plugin window on a private display and loads a cold history step"]
fn ci_next_history_cold_editor() {
    use crate::step02::{add_track, held, load_instrument, open_editor};

    let app = App::start(Opts::default());
    add_track(&app);
    load_instrument(&app, "KM Test Sine");
    open_editor(&app);
    let title = "Track 1: KM Test Sine";
    let editor = app.plugin_window(title);
    app.until_painted(&editor, (0, 0), editor.size);
    let pid = || {
        app.get("/api/engine").1["strips"][0]["pid"]
            .as_u64()
            .unwrap()
    };
    let helper = pid();
    command(&app, json!({"cmd":"set_tempo","bpm":91}));
    let destination = history(&app)["current"].clone();
    for i in 0..200 {
        command(&app, json!({"cmd":"set_tempo","bpm":100 + i % 40}));
    }
    command(&app, json!({"cmd":"set_tempo","bpm":166}));
    // Let the writer reach the last edit before timing the single Go To request.
    let path = app.dir.join("data/projects/Untitled/project.json");
    app.until("the final tempo in the project folder", 120.0, |_| {
        let project: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        (project["tempo"]["bpm"] == 166.0).then_some(())
    });
    assert!(
        steps(&history(&app))
            .iter()
            .any(|s| s["id"] == destination && s["has_snapshot"] == false)
    );
    let (status, reply) = app.post("/api/history/goto", json!({"step": destination}));
    assert_eq!(status, 200, "{reply}");
    assert_eq!(state(&app)["tempo"]["bpm"], 91.0);
    assert_eq!(pid(), helper);
    assert_eq!(app.plugin_window(title).id, editor.id);
    app.drag_in(&editor, (4, 32), (188, 0));
    app.until("the first native edit on the restored step", 10.0, |a| {
        (held(a)["1"] == 0.75).then_some(())
    });
    let tree = history(&app);
    assert!(
        steps(&tree)
            .iter()
            .any(|s| s["id"] == tree["current"] && s["parent"] == destination)
    );
}

#[test]
#[ignore = "runs the real window on a private display and reopens its project"]
fn ci_next_history_restart_keeps_the_branch() {
    let app = App::start(Opts::default());
    branch(&app);
    // A closing app writes what landed; a killed one may not have yet.
    app.stop(Signal::TERM);
    app.restart();
    let fork = app.until("a step with another line after the restart", 30.0, |app| {
        fork(&history(app))
    });
    let marker = shown(&app, "the fork marker", &format!("history.branch.{fork}"));
    assert_eq!(marker.name(), Some("1 other line"));
}
