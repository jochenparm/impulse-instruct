use super::*;

#[test]
#[ignore = "splits and rejoins a repeated clip on the private display"]
fn ci_timeline_split_and_join() {
    let app = App::start(Opts::default());
    app.fullscreen();
    let bar = 3840;
    command(&app, json!({"cmd":"add_track","name":"Keys"}));
    command(
        &app,
        json!({"cmd":"add_clip","track":0,"name":"Pulse","bars":1,
            "notes":[{"start":480,"len":240,"pitch":60,"vel":96}]}),
    );
    for (start, len) in [(0, 2 * bar), (3 * bar, bar)] {
        command(
            &app,
            json!({"cmd":"place_clip","clip":1,"start":start,"len":len,"offset":240}),
        );
    }
    let track = || app.get("/api/project").1["project"]["tracks"][0].clone();
    let before = track();
    app.click(&app.by_id("view.timeline"));
    let first = "timeline.placement.0.0";
    let right = "timeline.placement.0.3840";
    let original = app.by_id(first);
    app.click(&original);
    // Pick the second bar on the ruler while keeping the placement selected.
    let [left, _, end, _] = original.bounds.unwrap();
    let mut ruler = app.by_id("timeline.ruler");
    let [_, top, _, bottom] = ruler.bounds.unwrap();
    let x = left + (end - left) * 0.6;
    ruler.bounds = Some([x, top, x, bottom]);
    app.click(&ruler);
    app.key("ctrl+e");
    app.until("both halves selected after Split", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(first)?.toggled == Some(true) && tree.by_id(right)?.toggled == Some(true))
            .then_some(())
    });
    let split = track();
    let parts = &split["timeline"];
    assert_eq!(parts.as_array().unwrap().len(), 3);
    assert_eq!(parts[0]["len"], bar);
    assert_eq!(parts[0]["offset"], 240);
    assert_eq!(parts[1]["len"], bar);
    assert_eq!(parts[1]["offset"], bar + 240);
    assert_eq!(parts[2], before["timeline"][1]);
    app.key("ctrl+j");
    app.until("Join selects the new placement", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(first)?.toggled == Some(true)
            && tree.by_id(right).is_none()
            && tree.by_id("history.undo")?.name() == Some("Undo Join placements"))
        .then_some(())
    });
    let joined = track();
    let whole = &joined["timeline"][0];
    assert_eq!(joined["timeline"].as_array().unwrap().len(), 2);
    assert_eq!(whole["start"], 0);
    assert_eq!(whole["len"], 2 * bar);
    assert_eq!(joined["timeline"][1], before["timeline"][1]);
    let clips = joined["clips"].as_array().unwrap();
    let clip = clips.iter().find(|c| c["id"] == whole["clip"]).unwrap();
    let starts: Vec<_> = clip["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["start"].clone())
        .collect();
    assert_eq!(starts, [240, bar + 240]);
    app.shot("joined-placements");
    app.key("ctrl+z");
    app.until("one Undo restores both halves", 5.0, |_| {
        (track() == split).then_some(())
    });
    app.key("ctrl+z");
    app.until("another Undo restores the original placement", 5.0, |_| {
        (track() == before).then_some(())
    });
    // The playhead is at zero. The menu takes its split position from the
    // snap under the right-click, even after the pointer moves to the menu.
    let original = app.until("the original placement is painted", 5.0, |app| {
        let tree = app.tree();
        let body = tree.by_id(first)?;
        (body.bounds == original.bounds && tree.by_id(right).is_none()).then(|| body.clone())
    });
    app.right_click(&original);
    assert!(app.by_id("context.edit.join").disabled);
    app.click(&app.by_id("context.edit.split"));
    app.until("context Split selects the same halves", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(first)?.toggled == Some(true)
            && tree.by_id(right)?.toggled == Some(true)
            && track() == split)
            .then_some(())
    });
    app.right_click(&app.by_id(right));
    app.click(&app.by_id("context.edit.join"));
    app.until("context Join uses both selected halves", 5.0, |_| {
        (track() == joined).then_some(())
    });
}
