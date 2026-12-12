//! The history strip's branches: a fork marker after the step other lines
//! leave from, its menu, the checkpoint flag and every line in the history menu.
use serde_json::{Value, json};

use crate::app::{App, Opts, Signal};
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
}

/// Joins the `ci_` tier once the journal rebuilds the tree on reopen.
#[test]
#[ignore = "needs the journal's line refs (#107, next pull request)"]
fn next_history_restart_keeps_the_branch() {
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
