//! Copy two scene cells through the real keyboard, open a fresh project, paste and undo.
use crate::{
    app::{App, Opts},
    producer::{project, submit},
};
use serde_json::{Value, json};

#[test]
#[ignore = "opens a private window: scripts/acceptance.sh"]
fn ci_edit_clipboard_cross_project() {
    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Answer","notes":[{"start":120,"len":240,"pitch":62,"vel":74,"prob":0.5,"ratchet":2}]},
            {"cmd":"set_automation","clip":1,"target":{"id":7},"points":[{"tick":480,"value":0.25}]},
            {"cmd":"add_scene","name":"Verse"},
            {"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"add_clip","track":0,"name":"Turn","notes":[{"start":960,"len":480,"pitch":67}]},
            {"cmd":"add_scene","name":"Chorus"},
            {"cmd":"set_scene_clip","track":0,"scene":4,"clip":3}
        ]),
    );
    app.click(&app.by_id("menu.edit"));
    assert!(app.by_id("menu.edit.copy").disabled);
    assert!(app.by_id("menu.edit.paste").disabled);
    app.key("Escape");
    let source = project(&app);
    let cell = |scene: u32| format!("scenes.cell.{scene}.0.select");
    app.click(&app.by_id(&cell(2)));
    {
        let _shift = app.hold("shift");
        app.click(&app.by_id(&cell(4)));
    }
    app.until("both source cells selected", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(&cell(2))?.toggled == Some(true) && tree.by_id(&cell(4))?.toggled == Some(true))
            .then_some(())
    });
    app.click(&app.by_id("menu.edit"));
    assert!(!app.by_id("menu.edit.copy").disabled);
    app.key("Escape");
    app.key("ctrl+c");
    let (code, body) = app.post("/api/projects/new", json!({}));
    assert_eq!(code, 200, "{body}");
    app.until("empty replacement in the window", 10.0, |app| {
        let tree = app.tree();
        (tree.by_id("scenes.track.add").is_some()
            && tree.by_id("track.0.select").is_none()
            && project(app)["tracks"] == json!([]))
        .then_some(())
    });
    let empty = project(&app);
    app.key("ctrl+v");
    let pasted = app.until("both clips in the new project's scene slots", 5.0, |app| {
        let p = project(app);
        (p["scenes"].as_array()?.len() == 2 && p["tracks"][0]["clips"].as_array()?.len() == 2)
            .then_some(p)
    });
    let contents = |p: &Value, row: usize| {
        let id = &p["scenes"][row]["clips"]["0"];
        let clip = p["tracks"][0]["clips"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| &c["id"] == id)
            .unwrap();
        json!([clip["name"], clip["len"], clip["notes"], clip["automation"]])
    };
    for row in 0..2 {
        assert_eq!(contents(&pasted, row), contents(&source, row));
    }
    app.key("ctrl+z");
    app.until("one undo restores the entire fresh project", 5.0, |app| {
        (project(app) == empty).then_some(())
    });
    app.click(&app.by_id("menu.edit"));
    app.click(&app.by_id("menu.edit.paste"));
    app.until("the Edit menu pastes the same clipboard", 5.0, |app| {
        (project(app) == pasted).then_some(())
    });
}
