//! Select a scene cell once and edit its notes, steps and automation through the detail panel.
use crate::{
    app::{App, Opts},
    window::command,
};
use serde_json::{Value, json};

fn clip(app: &App) -> Value {
    app.get("/api/project").1["project"]["tracks"][0]["clips"][0].take()
}

#[test]
#[ignore = "drives the clip editors on a virtual display: scripts/acceptance.sh"]
fn ci_next_clip_editors() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let track = command(&app, json!({"cmd":"add_track","name":"Keys"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let id = command(
        &app,
        json!({"cmd":"add_clip","track":track,"name":"Answer","bars":2,"notes":[
        {"start":480,"len":480,"pitch":60,"vel":80},{"start":1440,"len":480,"pitch":62,"vel":100}]}),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    let scene = command(&app, json!({"cmd":"add_scene","name":"Verse"}))["created"][0]["scene"]
        .as_u64()
        .unwrap();
    command(
        &app,
        json!({"cmd":"set_scene_clip","track":track,"clip":id,"scene":scene}),
    );
    command(
        &app,
        json!({"cmd":"set_automation","clip":id,"target":{"id":1},"points":[{"tick":480,"value":0.2},{"tick":1440,"value":0.8}]}),
    );
    app.click(&app.by_id(&format!("scenes.cell.{scene}.{track}.select")));
    let key = |suffix: &str| format!("clip.{id}.{suffix}");
    let notes = clip(&app)["notes"].as_array().unwrap().clone();
    let select = |note: &Value| app.by_id(&key(&format!("note.{}.select", note["id"])));
    let mut origin = select(&notes[0]);
    let [left, _, _, bottom] = origin.bounds.unwrap();
    let [_, top, right, _] = select(&notes[1]).bounds.unwrap();
    // Start in empty space just outside the two notes; their bounds come from the painted roll.
    origin.bounds = Some([left - 3.0, bottom + 3.0, left - 3.0, bottom + 3.0]);
    {
        let _shift = app.hold("shift");
        app.drag(&origin, right - left + 6.0, top - bottom - 6.0);
    }
    let velocity = app.by_id("notes.selection.velocity");
    app.click(&velocity);
    app.key("ctrl+a");
    app.type_text("80");
    app.key("Return");
    app.until("both selected velocities change together", 5.0, |app| {
        let p = clip(app);
        (p["notes"].as_array()?.len() == 2 && p["notes"].as_array()?.iter().all(|n| n["vel"] == 80))
            .then_some(())
    });
    let mut selected = select(&notes[0]);
    let [left, top, right, bottom] = selected.bounds.unwrap();
    let width = right - left;
    // The midpoint of this note is a snap boundary. Start halfway inside its first step
    // so rounding a screen coordinate to a pixel cannot choose the adjacent step.
    selected.bounds = Some([left, top, left + width / 2.0, bottom]);
    app.drag(&selected, width, 0.0);
    app.until(
        "the two selected notes move by the same two steps",
        5.0,
        |app| {
            let p = clip(app);
            (p["notes"][0]["start"] == 960 && p["notes"][1]["start"] == 1920).then_some(())
        },
    );
    app.shot("clip-roll-selection");

    app.click(&app.by_id(&key("steps")));
    let step = app.by_id(&key("step.1.60"));
    app.click(&step);
    app.until("the painted step writes a sixteenth", 5.0, |app| {
        let p = clip(app);
        p["notes"]
            .as_array()?
            .iter()
            .any(|n| n["start"] == 240 && n["pitch"] == 60 && n["len"] == 240)
            .then_some(())
    });
    app.shot("clip-steps");

    app.click(&app.by_id(&key("automation")));
    let first_point = key("automation.point.480");
    assert_eq!(app.by_id(&first_point).toggled, Some(true));
    let value = app.by_id(&key("automation.point.value"));
    app.click(&value);
    app.key("ctrl+a");
    app.type_text("0.3");
    app.key("Return");
    assert_eq!(
        app.by_id(&first_point).toggled,
        Some(true),
        "an unapplied value keeps the point selected"
    );
    app.click(&app.by_id(&key("automation.point.select")));
    app.click(&app.by_id(&key("automation.point.select.1440")));
    let second_point = key("automation.point.1440");
    assert_eq!(app.by_id(&second_point).toggled, Some(true));
    app.click(&app.by_id(&key("automation.point.select")));
    app.click(&app.by_id(&key("automation.point.new")));
    assert_eq!(
        app.by_id(&second_point).toggled,
        Some(false),
        "a new point can share its draft coordinates with an existing point"
    );
    app.click(&app.by_id(&key("automation.graph")));
    app.click(&app.by_id(&key("automation.point.apply")));
    app.until(
        "a new point lands between the same clip's existing values",
        5.0,
        |app| {
            let p = clip(app);
            let points = p["automation"][0]["points"].as_array()?;
            (points.len() == 3
                && points[0]["tick"] == 480
                && points[1]["tick"] == 1440
                && points[2]["tick"].as_u64()?.abs_diff(1920) < 16
                && (points[2]["value"].as_f64()? - 0.5).abs() < 0.05)
                .then_some(())
        },
    );
    app.shot("clip-automation");

    app.click(&app.by_id(&key("roll")));
    let original = select(&notes[0]);
    let original_left = original.bounds.unwrap()[0];
    {
        let _shift = app.hold("shift");
        app.scroll_down(&original);
    }
    let panned = app.until("horizontal scrolling moves the notes left", 5.0, |app| {
        let tree = app.tree();
        let node = tree.by_id(original.id.as_deref()?)?;
        (node.bounds?[0] < original_left - 2.0).then(|| node.clone())
    });
    let [left, _, right, _] = panned.bounds.unwrap();
    {
        let _ctrl = app.hold("ctrl");
        app.scroll_down(&panned);
    }
    app.until(
        "continuous wheel zoom changes the painted note width",
        5.0,
        |app| {
            let tree = app.tree();
            let [a, _, b, _] = tree.by_id(original.id.as_deref()?)?.bounds?;
            (b - a < right - left - 2.0).then_some(())
        },
    );
}
