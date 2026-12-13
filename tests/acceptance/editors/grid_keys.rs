use super::*;

#[test]
#[ignore = "uses the roll and step grid in a private window"]
fn ci_edit_notes_by_grid() {
    let app = App::start(Opts::default());
    let track = keys_track(&app);
    let add = |cmd| command(&app, cmd);
    add(
        json!({"cmd":"add_clip","track":track,"name":"Phrase","notes":[
            {"start":500,"len":450,"pitch":60,"vel":80,"prob":0.5,"ratchet":2},
            {"start":1450,"len":240,"pitch":62,"vel":100}
        ]}),
    );
    add(json!({"cmd":"add_scene","name":"Intro"}));
    add(json!({"cmd":"set_scene_clip","track":track,"clip":1,"scene":2}));
    let notes = || by_id(&clips_on(&app, track), 1)["notes"].clone();
    let mut expected = notes();
    let click = |id| app.click(&app.by_id(id));
    let grid = |value: &str| {
        app.until(value, 5.0, |a| {
            (a.tree().by_id("clip.1.view.grid")?.value.as_deref() == Some(value)).then_some(())
        });
    };
    let landed = |expected: &Value, label: &str| {
        let undo = format!("Undo {label}");
        app.until(&undo, 5.0, |a| {
            let tree = a.tree();
            (tree.by_id("history.undo")?.name() == Some(undo.as_str()) && notes() == *expected)
                .then_some(())
        });
    };
    click("scenes.cell.2.0.select");
    grid("Grid 1/16");
    click("clip.1.note.1.select");
    app.until("only the first note is selected", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id("clip.1.note.1.select")?.toggled == Some(true)
            && tree.by_id("clip.1.note.2.select")?.toggled == Some(false))
        .then_some(())
    });
    app.key("right");
    expected[0]["start"] = json!(740);
    landed(&expected, "Move notes");
    app.key("ctrl+a");
    app.until("both notes are selected", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id("clip.1.note.1.select")?.toggled == Some(true)
            && tree.by_id("clip.1.note.2.select")?.toggled == Some(true))
        .then_some(())
    });
    app.key("ctrl+1");
    grid("Grid 1/32");
    app.key("shift+right");
    expected[0]["len"] = json!(570);
    expected[1]["len"] = json!(360);
    landed(&expected, "Resize notes");
    let strip = app.tree();
    assert!(strip.nodes.iter().any(|n| {
        n.name() == Some("you: 2 note edits") && n.value.as_deref() == Some("your step, current")
    }));
    app.shot("grouped-note-edits");
    app.key("ctrl+z");
    expected[0]["len"] = json!(450);
    expected[1]["len"] = json!(240);
    landed(&expected, "Move notes");
    app.key("ctrl+4");
    grid("Grid Off");
    app.key("left");
    expected[0]["start"] = json!(739);
    expected[1]["start"] = json!(1449);
    landed(&expected, "Move notes");
    app.key("ctrl+4");
    grid("Grid 1/32");
    app.key("ctrl+2");
    grid("Grid 1/16");
    app.key("ctrl+2");
    grid("Grid 1/8");
    // Steps always uses sixteenths, independently of the piano roll.
    click("clip.1.steps");
    app.by_id("clip.1.step.3.60");
    app.key("ctrl+a");
    app.key("shift+left");
    expected[0]["len"] = json!(210);
    expected[1]["len"] = json!(1);
    landed(&expected, "Resize notes");
    app.key("ctrl+z");
    expected[0]["len"] = json!(450);
    expected[1]["len"] = json!(240);
    landed(&expected, "Move notes");
}
