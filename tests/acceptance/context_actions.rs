//! Right-click real objects, act on the original selection, and undo each edit.
use crate::{
    app::{App, Opts},
    producer::{project, submit},
};
use serde_json::json;

#[test]
#[ignore = "opens a private window: scripts/acceptance.sh"]
fn ci_edit_context_actions() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":0,"name":"Answer","notes":[{"start":480,"len":480,"pitch":60},{"start":1440,"len":480,"pitch":62}]},
            {"cmd":"add_scene","name":"Intro"},
            {"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"place_clip","clip":1,"start":3840,"len":3840}
        ]),
    );
    let before = project(&app);
    let cell = "scenes.cell.2.0.select";
    let right = |id: &str| app.right_click(&app.by_id(id));
    let click = |id: &str| app.click(&app.by_id(id));
    let undo = || {
        app.key("ctrl+z");
        app.until("Undo restored the original musical objects", 5.0, |app| {
            (project(app) == before).then_some(())
        });
    };
    right(cell);
    assert!(!app.by_id("clip.1.lock").disabled);
    click("context.edit.copy");
    right("track.0.select");
    assert!(!app.by_id("track.0.clip.add").disabled);
    assert!(app.by_id("context.edit.copy").disabled);
    click("context.edit.paste");
    app.until("track menu pasted one unassigned clip", 5.0, |app| {
        let p = project(app);
        (p["tracks"][0]["clips"].as_array()?.len() == 2 && p["scenes"] == before["scenes"])
            .then_some(())
    });
    undo();

    click(cell);
    click("clip.1.note.1.select");
    app.click_with(&app.by_id("clip.1.note.2.select"), "shift");
    right("clip.1.note.1.select");
    assert!(!app.by_id("context.edit.copy").disabled);
    assert_eq!(project(&app), before);
    app.shot("note-actions");
    click("context.remove");
    app.until(
        "the two selected notes were removed in one transaction",
        5.0,
        |app| (project(app)["tracks"][0]["clips"][0]["notes"] == json!([])).then_some(()),
    );
    undo();
    right("clip.1.note.1.select");
    app.by_id("context.remove");
    submit(
        &app,
        json!([{"cmd":"move_notes","clip":1,"ids":[1],"ticks":240,"semitones":0}]),
    );
    app.until(
        "the menu retired when the captured note changed",
        5.0,
        |app| app.tree().by_id("context.remove").is_none().then_some(()),
    );
    undo();

    click("view.timeline");
    let id = "timeline.placement.0.3840";
    right(id);
    click("context.remove");
    app.until(
        "the placement menu removes only its original placement",
        5.0,
        |app| {
            let p = project(app);
            (p["tracks"][0]["timeline"] == json!([])
                && p["tracks"][0]["clips"] == before["tracks"][0]["clips"])
                .then_some(())
        },
    );
    undo();
    // Drag from the empty bar on the left across the placement, then right-click inside it.
    let mut origin = app.by_id("timeline.track.0.lane");
    let [l, t, r, b] = app.by_id(id).bounds.unwrap();
    let w = r - l;
    let x = l - w * 0.5;
    let y = (t + b) * 0.5;
    origin.bounds = Some([x, y, x, y]);
    app.drag(&origin, w * 1.6, 0.0);
    app.by_id("timeline.track.0.range");
    right(id);
    assert!(!app.by_id("context.edit.copy").disabled);
    assert!(
        app.tree().by_id("context.remove").is_none(),
        "the time selection owns the menu"
    );
    app.shot("time-selection-actions");
    click("context.edit.copy");
    assert_eq!(project(&app), before);
}

#[test]
#[ignore = "opens a private window: scripts/acceptance.sh"]
fn ci_context_menu_keeps_the_timeline_caret_at_the_paste_destination() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse"},
            {"cmd":"place_clip","clip":1,"start":0,"len":3840}
        ]),
    );
    app.click(&app.by_id("view.timeline"));
    let source = app.by_id("timeline.placement.0.0");
    let [left, _, right, _] = source.bounds.unwrap();
    let bar_width = right - left;
    app.click(&source);
    app.key("ctrl+c");
    let lane_at = |bar: f64| {
        let mut lane = app.by_id("timeline.track.0.lane");
        let [_, top, _, bottom] = lane.bounds.unwrap();
        let x = left + (bar + 0.12) * bar_width;
        let y = (top + bottom) * 0.5;
        lane.bounds = Some([x, y, x, y]);
        lane
    };
    app.click(&lane_at(2.0));
    app.right_click(&lane_at(5.0));
    app.by_id("context.edit.paste");
    app.key("Escape");
    app.click(&app.by_id("timeline.arrange"));
    app.click(&app.by_id("timeline.placement"));
    let displayed: u64 = app
        .by_id("timeline.placement.start")
        .value
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        displayed,
        5 * 3840,
        "Start tick follows the empty-lane menu target"
    );
    app.key("Escape");
    app.key("Escape");
    app.key("ctrl+v");
    let pasted = app.until("the copied clip appeared on the timeline", 5.0, |app| {
        let p = project(app);
        p["tracks"][0]["timeline"]
            .as_array()?
            .iter()
            .find(|p| p["clip"] != 1)?["start"]
            .as_u64()
    });
    assert_eq!(pasted, displayed, "Paste uses the tick shown in Arrange");
}

#[test]
#[ignore = "opens a private window: scripts/acceptance.sh"]
fn ci_context_menu_pastes_after_an_unrelated_track_is_renamed() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse"},
            {"cmd":"add_scene","name":"Verse"},
            {"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"add_track","name":"Bass"}
        ]),
    );
    app.right_click(&app.by_id("scenes.cell.2.0.select"));
    app.click(&app.by_id("context.edit.copy"));
    app.right_click(&app.by_id("track.0.select"));
    app.by_id("context.edit.paste");
    submit(
        &app,
        json!([{"cmd":"rename_track","track":3,"name":"Other"}]),
    );
    let paste = app.by_id("context.edit.paste");
    assert!(!paste.disabled);
    app.click(&paste);
    app.until(
        "the menu pasted into Keys after Bass was renamed",
        5.0,
        |app| {
            let p = project(app);
            (p["tracks"][0]["clips"].as_array()?.len() == 2 && p["tracks"][1]["name"] == "Other")
                .then_some(())
        },
    );
}
