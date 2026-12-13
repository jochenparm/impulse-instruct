use crate::{
    app::{App, Opts},
    producer::{project, submit},
};
use serde_json::{Value, json};

fn verify(app: &App, before: &Value, track: usize, id: &str, len: u32) -> Value {
    let clip = before["next_id"].as_u64().unwrap();
    let after = app.until("one new clip selected with its roll open", 5.0, |app| {
        let t = app.tree();
        t.by_id(&format!("clip.{clip}.roll.pointer"))?;
        (t.by_id(id)?.toggled == Some(true)).then(|| project(app))
    });
    let old = before["tracks"][track]["clips"].as_array().unwrap();
    let clips = after["tracks"][track]["clips"].as_array().unwrap();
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
    let p = verify(&app, &before, 0, id, 3840);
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
    let p = verify(&app, &before, 0, "timeline.placement.0.3840", 3360);
    let placements = &p["tracks"][0]["timeline"];
    assert_eq!(placements.as_array().unwrap().len(), 2);
    assert_eq!(placements[0], before["tracks"][0]["timeline"][0]);
    assert_eq!(placements[1]["clip"], before["next_id"]);
    assert_eq!(placements[1]["start"], 3840);
    assert_eq!(placements[1]["len"], 3360);
}

#[test]
#[ignore = "adds scenes and clips from the last row of the live grid"]
fn ci_create_from_scene_row() {
    let app = App::start(Opts::default());
    app.fullscreen();
    let setup = |name| {
        submit(
            &app,
            json!([
                {"cmd":"add_track","name":"Bass"},
                {"cmd":"add_track","name":name}
            ]),
        );
    };
    setup("Lead");
    let plus = "track.1.scene-clip.add";
    let empty = project(&app);
    app.click(&app.by_id(plus));
    let first = verify(&app, &empty, 1, "scenes.cell.3.1.select", 3840);
    assert_eq!(first["scenes"][0]["clips"], json!({"1":2}));
    assert_eq!(first["tracks"][0], empty["tracks"][0]);

    // The column returns at the same position with the same numeric track ID.
    let restored = app.until("the original grid after Undo", 5.0, |a| {
        let t = a.tree();
        let add = t.by_id(plus)?;
        (t.by_id("scenes.cell.3.1.select").is_none()
            && add.name()? == "Add a clip on Lead in a new scene")
            .then(|| add.clone())
    });
    app.drag_then(&restored, 0.0, 0.0, || {
        assert_eq!(app.post("/api/undo", json!(null)).0, 200);
        setup("Reed");
        app.until("the replacement track and its last slot", 5.0, |a| {
            let t = a.tree();
            (t.by_id("track.1.select")?.name()? == "Reed" && t.by_id(plus).is_some()).then_some(())
        });
    });
    app.click(&app.by_id("scene.add"));
    let scene = app.until("a single empty scene", 5.0, |a| {
        let p = project(a);
        (p["scenes"].as_array()?.len() == 1 && p["scenes"][0]["id"] == 2).then_some(p)
    });
    assert_eq!(scene["scenes"][0]["clips"], json!({}));
    assert_eq!(scene["tracks"][1]["clips"], json!([]));
    let add = app.until("the two plus buttons below the first row", 5.0, |a| {
        let t = a.tree();
        let slot = t.by_id("scenes.cell.2.1.select")?.bounds?;
        let add = t.by_id(plus)?;
        let label = t.by_id("scene.add")?.bounds?;
        (add.bounds?[1] >= slot[3] && label[1] == add.bounds?[1]).then(|| add.clone())
    });
    app.shot("scenes-add-row");
    app.click(&add);
    let second = verify(&app, &scene, 1, "scenes.cell.4.1.select", 3840);
    assert_eq!(second["scenes"][0], scene["scenes"][0]);
    assert_eq!(second["scenes"][1]["clips"], json!({"1":3}));
}
