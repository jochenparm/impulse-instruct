//! The new shell's ask-or-do line and history strip.
use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::tree::Node;
use crate::window::command;

fn project(app: &App) -> Value {
    app.get("/api/project").1
}

fn tempo(app: &App) -> Option<f64> {
    project(app)["project"]["tempo"]["bpm"].as_f64()
}

fn track_named(app: &App, name: &str) -> bool {
    project(app)["project"]["tracks"]
        .as_array()
        .is_some_and(|t| t.iter().any(|t| t["name"] == name))
}

fn label_of(app: &App, id: &str) -> Option<String> {
    app.tree().by_id(id)?.name().map(str::to_owned)
}

/// Focus the line with Ctrl+K and wait until it has the keyboard.
fn focus_line(app: &App) {
    app.key("ctrl+k");
    app.until("the ask line has keyboard focus", 5.0, |app| {
        let tree = app.tree();
        let focused = tree.focused.and_then(|i| tree.nodes.get(i))?;
        (focused.id.as_deref() == Some("ask.input")).then_some(())
    });
}

/// The history chips in the strip, left to right.
fn chips(app: &App) -> Vec<Node> {
    let mut chips: Vec<Node> = app
        .tree()
        .nodes
        .into_iter()
        .filter(|n| {
            n.bounds.is_some()
                && n.id
                    .as_deref()
                    .is_some_and(|i| i.starts_with("history.step."))
        })
        .collect();
    chips.sort_by(|a, b| a.bounds.unwrap()[0].total_cmp(&b.bounds.unwrap()[0]));
    chips
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_ask_command() {
    let app = App::start(Opts::default());
    focus_line(&app);
    app.type_text("add tr");
    let rows = app.until("suggestions under the line", 5.0, |app| {
        let tree = app.tree();
        let command = tree.by_id("ask.suggest.add_track")?.clone();
        let ask = tree.by_id("ask.suggest.producer")?.bounds?;
        Some((command, ask))
    });
    assert!(
        rows.0.bounds.unwrap()[1] < rows.1[1],
        "Ask the Producer is the last row"
    );
    // A chosen suggestion leaves the caret after it, ready for its arguments.
    app.click(&rows.0);
    app.until("the chosen command in the focused line", 5.0, |app| {
        let tree = app.tree();
        let focused = tree.focused.and_then(|i| tree.nodes.get(i))?;
        (focused.id.as_deref() == Some("ask.input")
            && focused.value.as_deref() == Some("/add_track "))
        .then_some(())
    });
    app.type_text("name=Bass\n");
    app.until("the completed command adds a track", 5.0, |app| {
        track_named(app, "Bass").then_some(())
    });
    assert_eq!(
        project(&app)["undo"].as_str(),
        Some("add_track name=Bass"),
        "the typed text labels the step"
    );
    app.shot("top-bar");

    focus_line(&app);
    app.type_text("/remove_track track=99\n");
    let reason = app.until("the refusal beside the line", 5.0, |app| {
        label_of(app, "ask.error")
    });
    assert!(reason.contains("99"), "{reason}");
    focus_line(&app);
    app.type_text("/set_tempo bpm=fast\n");
    app.until("the reason a typed command cannot run", 5.0, |app| {
        label_of(app, "ask.error").filter(|why| *why != reason)
    });
    assert_eq!(tempo(&app), Some(120.0));
    app.shot("refused");
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_ask_producer() {
    let app = App::start(Opts {
        script: Some(json!({ "producer": [
            { "calls": [["set_tempo", { "bpm": 97 }]] },
            { "text": "97 it is." },
        ] })),
        ..Opts::default()
    });
    // A bar takes 12 s: the Producer's change waits for the next bar line.
    command(
        &app,
        json!({"cmds": [{"cmd": "set_tempo", "bpm": 20}, {"cmd": "play"}]}),
    );
    focus_line(&app);
    app.type_text("a little faster, please\n");
    app.until("the line says the Producer is working", 10.0, |app| {
        (label_of(app, "ask.status")? == "The Producer is working").then_some(())
    });
    app.shot("producer-working");
    app.until("the Producer's reply", 20.0, |app| {
        (label_of(app, "ask.status")? == "97 it is.").then_some(())
    });
    assert_eq!(tempo(&app), Some(97.0));
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_ask_cancel() {
    let app = App::start(Opts {
        // The stand-in takes its time over the change, as a slow model would;
        // a stop counts between rounds, so the turn ends once that reply is in.
        script: Some(json!({ "producer": [
            { "calls": [["set_tempo", { "bpm": 97 }]], "delay_ms": 5000 },
            { "text": "97 it is." },
        ] })),
        ..Opts::default()
    });
    // At the least window, too, a running request can be stopped.
    app.resize(800, 500);
    let before = project(&app)["undo"].clone();
    focus_line(&app);
    app.type_text("a little faster, please\n");
    let cancel = app.until("the stop control while the request runs", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("ask.status")?.name()? == "The Producer is working").then_some(())?;
        tree.by_id("ask.cancel").cloned()
    });
    let [left, top, right, bottom] = cancel.bounds.unwrap();
    let field = app.by_id("ask.input").bounds.unwrap();
    assert!(
        left >= field[2] && right <= 800.0 && right - left >= 34.0 && bottom - top >= 34.0,
        "the stop control at {:?}, the field to {}",
        cancel.bounds,
        field[2]
    );
    app.shot("working-800");
    app.click(&cancel);
    app.until("the line says the request was cancelled", 15.0, |app| {
        (label_of(app, "ask.status")? == "Cancelled; nothing was changed.").then_some(())
    });
    assert_eq!(tempo(&app), Some(120.0));
    assert_eq!(project(&app)["undo"], before, "a step landed");
    assert!(
        app.tree().by_id("ask.cancel").is_none(),
        "the stop control outlives its request"
    );
    app.shot("cancelled-800");
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_ask_stop_while_the_last_reply_comes() {
    let app = App::start(Opts {
        // The change is staged in the first round; the last words are slow.
        script: Some(json!({ "producer": [
            { "calls": [["set_tempo", { "bpm": 97 }]] },
            { "text": "97 it is.", "delay_ms": 7123 },
        ] })),
        ..Opts::default()
    });
    let before = project(&app)["undo"].clone();
    focus_line(&app);
    app.type_text("a little faster, please\n");
    // The stand-in logs as it starts to wait for the second reply.
    app.until("the last reply to be on its way", 10.0, |app| {
        let log = std::fs::read_to_string(app.dir.join("app.log")).ok()?;
        log.contains("script: the next reply comes in 7123 ms")
            .then_some(())
    });
    let cancel = app.until("the stop control while the request runs", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("ask.status")?.name()? == "The Producer is working").then_some(())?;
        tree.by_id("ask.cancel").cloned()
    });
    assert_eq!(tempo(&app), Some(120.0), "the change is only staged");
    app.click(&cancel);
    let outcome = app.until("the stopped request to end", 15.0, |app| {
        let tree = app.tree();
        if tree.by_id("ask.cancel").is_some() {
            return None;
        }
        tree.by_id("ask.status")?.name().map(str::to_owned)
    });
    assert_eq!(outcome, "Cancelled; nothing was changed.");
    assert_eq!(tempo(&app), Some(120.0));
    assert_eq!(project(&app)["undo"], before, "a step landed");
    app.shot("stopped");
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_history_steps() {
    let app = App::start(Opts {
        script: Some(json!({ "producer": [
            { "calls": [["add_track", { "name": "Drums", "role": "drums" }]] },
            { "text": "Drums are in." },
        ] })),
        ..Opts::default()
    });
    command(&app, json!({"cmd": "set_tempo", "bpm": 90}));
    let first = app.until("the first tempo edit", 5.0, |app| {
        let first = chips(app).into_iter().next()?;
        (first.value.as_deref() == Some("outside step, current")).then_some(first)
    });
    for bpm in [100, 110] {
        command(&app, json!({"cmd": "set_tempo", "bpm": bpm}));
    }
    let group = app.until("three tempo changes in a single chip", 5.0, |app| {
        let chips = chips(app);
        (chips.len() == 1 && chips[0].name() == Some("API: 3 tempo changes"))
            .then(|| chips[0].clone())
    });
    assert_eq!(group.value.as_deref(), Some("outside step, current"));
    assert_ne!(first.id, group.id);

    focus_line(&app);
    app.type_text("bring in some drums\n");
    let agent = app.until("the Producer's step in the strip", 10.0, |app| {
        let chips = chips(app);
        (chips.len() == 2 && chips[1].value.as_deref() == Some("agent step, current"))
            .then(|| chips[1].clone())
    });
    assert_eq!(agent.value.as_deref(), Some("agent step, current"));
    assert!(agent.name().unwrap().starts_with("Producer: "), "{agent:?}");
    assert!(track_named(&app, "Drums"));
    app.shot("history");

    app.click(&app.by_id(group.id.as_deref().unwrap()));
    app.until("the last step in the group", 5.0, |app| {
        (tempo(app) == Some(110.0) && !track_named(app, "Drums")).then_some(())
    });
    app.click(&app.by_id("history.older"));
    let first_row = first
        .id
        .as_deref()
        .unwrap()
        .replace("history.step.", "history.older.");
    app.click(&app.by_id(&first_row));
    app.until("the first step's state", 5.0, |app| {
        (tempo(app) == Some(90.0) && !track_named(app, "Drums")).then_some(())
    });
    app.until("the first chip marked current", 5.0, |app| {
        let chips = chips(app);
        (chips.first()?.id == first.id
            && chips[0].value.as_deref() == Some("outside step, current")
            && chips.get(1)?.name() == Some("API: 2 tempo changes")
            && chips[1].value.as_deref() == Some("outside step, undone"))
        .then_some(())
    });
    app.click(&app.by_id("history.redo"));
    app.until("redo returns the second step", 5.0, |app| {
        let chips = chips(app);
        (tempo(app) == Some(100.0)
            && chips.first()?.name() == Some("API: 2 tempo changes")
            && chips[0].value.as_deref() == Some("outside step, current")
            && chips.get(1)?.value.as_deref() == Some("outside step, undone"))
        .then_some(())
    });
    assert!(!track_named(&app, "Drums"));
}
