use super::*;

#[test]
#[ignore = "duplicates selected clips through the real keyboard and placement menu"]
fn ci_edit_duplicate_clips() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse","bars":1,
                "notes":[{"start":120,"len":240,"pitch":62,"vel":84}]},
            {"cmd":"add_scene","name":"Intro"},
            {"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"add_clip","track":0,"name":"Turn","bars":1},
            {"cmd":"add_scene","name":"Outro"},
            {"cmd":"set_scene_clip","track":0,"scene":4,"clip":3},
            {"cmd":"place_clip","clip":1,"start":0,"len":3840,"offset":120}
        ]),
    );
    let before = project(&app);
    let selected = |id: &str| {
        app.until("the selected object in the window", 5.0, |app| {
            (app.tree().by_id(id)?.toggled == Some(true)).then_some(())
        });
    };
    let undo = || {
        app.key("ctrl+z");
        app.until(
            "one Undo removes the copies and restores the original arrangement",
            5.0,
            |app| (project(app) == before).then_some(()),
        );
    };
    let first = "scenes.cell.2.0.select";
    app.click(&app.by_id(first));
    selected(first);
    app.key("ctrl+d");
    let copied = app.until("a new scene after the occupied destination", 5.0, |app| {
        let p = project(app);
        (p["scenes"].as_array()?.len() == 3).then_some(p)
    });
    let row = &copied["scenes"][2];
    let new_id = &row["clips"]["0"];
    assert_eq!(
        &copied["scenes"].as_array().unwrap()[..2],
        before["scenes"].as_array().unwrap()
    );
    assert_ne!(new_id, 1);
    let clips = copied["tracks"][0]["clips"].as_array().unwrap();
    let duplicate = clips.iter().find(|c| &c["id"] == new_id).unwrap();
    assert_eq!(duplicate["notes"], before["tracks"][0]["clips"][0]["notes"]);
    selected(&format!("scenes.cell.{}.0.select", row["id"]));
    undo();

    app.click(&app.by_id("view.timeline"));
    let placement = "timeline.placement.0.0";
    app.right_click(&app.by_id(placement));
    app.click(&app.by_id("context.edit.duplicate"));
    let dest = "timeline.placement.0.3840";
    selected(dest);
    let copy = project(&app);
    let lane = &copy["tracks"][0]["timeline"];
    assert_eq!(lane[0], before["tracks"][0]["timeline"][0]);
    assert_ne!(lane[1]["clip"], 1);
    assert_eq!(lane[1]["offset"], 120);
    assert_eq!(lane[1]["len"], 3840);
    app.click(&app.by_id("menu.edit"));
    assert!(app.by_id("menu.edit.paste").disabled);
    app.click(&app.by_id("menu.edit.duplicate"));
    selected("timeline.placement.0.7680");
    app.key("ctrl+z");
    app.until("one Undo returns to the first duplicate", 5.0, |app| {
        (project(app) == copy).then_some(())
    });
    undo();
}
