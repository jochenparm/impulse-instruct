use crate::{
    app::{App, Opts},
    producer::{project, submit},
};
use serde_json::{Value, json};

fn verify(app: &App, before: &Value, id: &str, len: u32) -> Value {
    let clip = before["next_id"].as_u64().unwrap();
    let after = app.until("one new clip selected with its roll open", 5.0, |app| {
        let t = app.tree();
        t.by_id(&format!("clip.{clip}.roll.pointer"))?;
        (t.by_id(id)?.toggled == Some(true)).then(|| project(app))
    });
    let old = before["tracks"][0]["clips"].as_array().unwrap();
    let clips = after["tracks"][0]["clips"].as_array().unwrap();
    assert_eq!(clips.len(), old.len() + 1);
    assert_eq!(&clips[..old.len()], old);
    assert_eq!(clips[old.len()]["id"], clip);
    assert_eq!(clips[old.len()]["len"], len);
    assert!(clips[old.len()]["notes"].as_array().unwrap().is_empty());
    assert_eq!(app.get("/api/project").1["performance"]["playing"], false);
    app.key("ctrl+z");
    app.until("one Undo removes the clip and its assignment", 5.0, |a| {
        (&project(a) == before).then_some(())
    });
    after
}

#[test]
#[ignore = "double-clicks an empty scene slot in the real window"]
fn ci_create_clip_in_empty_slot() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_scene","name":"Intro"}
        ]),
    );
    let before = project(&app);
    let id = "scenes.cell.1.0.select";
    app.double_click(&app.by_id(id));
    let p = verify(&app, &before, id, 3840);
    assert_eq!(p["scenes"][0]["clips"]["0"], before["next_id"]);
}

#[test]
#[ignore = "double-clicks an empty bar in the Timeline"]
fn ci_create_clip_in_empty_bar() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"bars":1},
            {"cmd":"place_clip","clip":1,"start":0,"len":3840},
            {"cmd":"set_meter_change","bar":2,"num":7,"den":8}
        ]),
    );
    let before = project(&app);
    app.click(&app.by_id("view.timeline"));
    let [l, _, r, _] = app.by_id("timeline.placement.0.0").bounds.unwrap();
    let mut lane = app.by_id("timeline.track.0.lane");
    let [_, top, _, bottom] = lane.bounds.unwrap();
    let x = r + (r - l) / 4.0;
    lane.bounds = Some([x, top, x, bottom]);
    app.double_click(&lane);
    let p = verify(&app, &before, "timeline.placement.0.3840", 3360);
    let placements = &p["tracks"][0]["timeline"];
    assert_eq!(placements.as_array().unwrap().len(), 2);
    assert_eq!(placements[0], before["tracks"][0]["timeline"][0]);
    assert_eq!(placements[1]["clip"], before["next_id"]);
    assert_eq!(placements[1]["start"], 3840);
    assert_eq!(placements[1]["len"], 3360);
}
