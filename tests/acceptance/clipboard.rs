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
            {"cmd":"set_midi_lane","clip":1,"lane":{"kind":"cc","controller":74},"points":[
                {"tick":120,"value":17,"shape":"linear"},{"tick":720,"value":94,"shape":"step"}
            ]},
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
        if row == 0 {
            assert_eq!(clip["midi"][1]["value"], 94);
        }
        json!([
            clip["name"],
            clip["len"],
            clip["notes"],
            clip["automation"],
            clip["midi"]
        ])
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

#[test]
#[ignore = "pastes at the insertion tick chosen in the Timeline or its locator controls"]
fn ci_edit_clipboard_timeline_cursor() {
    let app = App::start(Opts::default());
    app.fullscreen();
    let bar = 3840;
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Theme"},
            {"cmd":"place_clip","clip":1,"start":0,"len":bar}
        ]),
    );
    app.click(&app.by_id("view.timeline"));
    let source = app.by_id("timeline.placement.0.0");
    let [left, _, right, _] = source.bounds.unwrap();
    let width = right - left;
    app.click(&source);
    app.key("ctrl+c");
    let at_bar = |id, n| {
        let mut node = app.by_id(id);
        let [_, top, _, bottom] = node.bounds.unwrap();
        let x = left + (f64::from(n) + 0.3) * width;
        let y = (top + bottom) / 2.0;
        node.bounds = Some([x, y, x, y]);
        node
    };
    let paste_at = |tick| {
        app.key("ctrl+v");
        app.until("a new placement at the requested tick", 5.0, |app| {
            project(app)["tracks"][0]["timeline"]
                .as_array()?
                .iter()
                .any(|p| p["start"] == tick && p["clip"] != 1)
                .then_some(())
        });
    };
    app.click(&at_bar("timeline.track.0.lane", 2));
    app.click(&at_bar("timeline.ruler", 4));
    paste_at(4 * bar);

    let undo_paste = || {
        app.key("ctrl+z");
        app.until("Undo removes the paste", 5.0, |app| {
            (project(app)["tracks"][0]["timeline"].as_array()?.len() == 1).then_some(())
        });
    };
    undo_paste();
    app.click(&app.by_id("timeline.arrange"));
    app.click(&app.by_id("timeline.placement"));
    let start = app.by_id("timeline.placement.start");
    assert_eq!(start.value.as_deref(), Some("15360"));
    app.drag(&start, 35.0, 0.0);
    let edited = app.until("the adjusted start tick", 5.0, |app| {
        let tick = app
            .tree()
            .by_id("timeline.placement.start")?
            .value
            .as_ref()?
            .parse::<u32>()
            .ok()?;
        (tick > 4 * bar).then_some(tick)
    });
    app.key("Escape");
    app.key("Escape");
    paste_at(edited);
    undo_paste();

    app.right_click(&at_bar("timeline.ruler", 5));
    app.click(&app.by_id("timeline.marker.add"));
    let (marker_id, marker_tick) = app.until("the locator at the clicked bar", 5.0, |app| {
        let project = project(app);
        let marker = project["markers"].as_array()?.first()?;
        Some((marker["id"].as_u64()?, marker["tick"].as_u64()? as u32))
    });
    assert!(marker_tick >= 5 * bar);
    paste_at(marker_tick);
    undo_paste();

    app.click(&at_bar("timeline.track.0.lane", 2));
    app.click(&app.by_id(&format!("timeline.marker.{marker_id}")));
    paste_at(marker_tick);
}

mod duplicate;
