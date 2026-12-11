//! A Producer proposal appears in Scenes before its single bar-line commit.
use crate::{
    app::{App, Opts},
    producer::{log_since, rev, submit, view},
};
use serde_json::json;

#[test]
#[ignore = "drives a scripted Producer on a virtual display: scripts/acceptance.sh"]
fn ci_next_scene_proposal() {
    let app = App::start(Opts {
        ui: "next",
        script: Some(json!({ "producer": [
            {"calls": [["add_scene", {"name":"Bridge"}],
                       ["set_scene_clip", {"scene":3,"track":0,"clip":1}]]},
            {"text":"The bridge is ready."}
        ]})),
        ..Opts::default()
    });
    let made = submit(
        &app,
        json!([
            {"cmd":"set_tempo","bpm":60},
            {"cmd":"set_meter","num":8,"den":4},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Answer","launch":false},
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"set_owner","track":2,"owner":"Skye"}
        ]),
    );
    assert_eq!(
        made,
        [json!({"track":0}), json!({"clip":1}), json!({"track":2})]
    );
    assert_eq!(app.by_id("mixer.track.2.owner").name(), Some("Skye · idle"));

    app.click(&app.by_id("transport.play"));
    let before = rev(&app);
    app.key("ctrl+k");
    app.type_text("Prepare a bridge");
    app.key("Return");

    let remaining = |app: &App| {
        let tree = app.tree();
        let row = tree.by_id("scene.3.preview")?;
        let cell = tree.by_id("scenes.cell.3.0.preview")?;
        let who = tree.by_id("scenes.upcoming")?.name()?;
        let time = who.strip_prefix("Producer · bar 2 · in ")?;
        if row.name()? != "Bridge"
            || row.value.as_deref()? != format!("Up next · bar 2 · in {time}")
            || cell.value.as_deref()? != who
            || !cell.name()?.ends_with(" · Answer")
        {
            return None;
        }
        let beats = if time == "1 bar" {
            8
        } else {
            time.split_once(' ')?.0.parse::<u32>().ok()?
        };
        Some(beats)
    };
    let first = app.until("the proposed row, clip and landing time", 6.0, remaining);
    let proposed = app.tree();
    assert_eq!(proposed.by_id("scene.3.preview").unwrap().role, "Label");
    assert_eq!(
        proposed.by_id("scenes.cell.3.0.preview").unwrap().role,
        "Label"
    );
    assert!(proposed.by_id("scene.3.launch").is_none());
    assert!(proposed.by_id("scenes.cell.3.0.select").is_none());
    app.shot("producer-scene-preview");
    app.until(
        "the visible countdown advances before landing",
        3.0,
        |app| remaining(app).filter(|beats| *beats > 0 && *beats < first),
    );
    let queued = view(&app);
    assert_eq!(queued["project"]["rev"], before);
    assert!(queued["project"]["scenes"].as_array().unwrap().is_empty());

    app.until(
        "the proposed scene becomes editable at the bar line",
        11.0,
        |app| {
            let tree = app.tree();
            let cell = tree.by_id("scenes.cell.3.0.select")?;
            (cell.name()?.ends_with(" · Answer")
                && tree.by_id("scene.3.preview").is_none()
                && tree.by_id("scenes.upcoming").is_none())
            .then_some(())
        },
    );
    let landed = view(&app);
    assert_eq!(landed["project"]["rev"], before + 1);
    assert_eq!(landed["project"]["scenes"][0]["clips"]["0"], 1);
    let entries = log_since(&app, before);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["author"],
        json!({"kind":"agent","name":"Producer"})
    );
}
