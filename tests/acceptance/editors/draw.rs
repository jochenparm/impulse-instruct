use super::*;

#[test]
#[ignore = "opens a piano roll on the private display"]
fn ci_roll_pointer_draw() {
    let app = App::start(Opts::default());
    let track = keys_track(&app);
    let clip = open_clip(&app, track, "Phrase", "Intro");
    let id = |suffix: &str| format!("clip.{clip}.{suffix}");
    let notes = || by_id(&clips_on(&app, track), clip)["notes"].clone();
    let before = notes();
    let mode = |draw: bool| {
        app.until("the header shows the selected roll tool", 5.0, |a| {
            let tree = a.tree();
            (tree.by_id(&id("roll.draw"))?.toggled == Some(draw)
                && tree.by_id(&id("roll.pointer"))?.toggled == Some(!draw))
            .then_some(())
        });
    };
    let empty = |n: u64| {
        let mut cell = app.by_id(&id(&format!("note.{n}.select")));
        let (x, _) = cell.center().unwrap();
        let (_, y) = app.by_id(&id("roll.pitch.64")).center().unwrap();
        cell.bounds = Some([x, y, x, y]);
        cell
    };
    let added = || {
        app.until("one new note above both originals", 5.0, |_| {
            let current = notes();
            let list = current.as_array()?;
            (list.len() == 3 && before.as_array()?.iter().all(|note| list.contains(note)))
                .then(|| list.iter().find(|note| note["pitch"] == 64).cloned())?
        })
    };
    let undo = || {
        app.key("ctrl+z");
        app.until("one Undo restores both originals", 5.0, |_| {
            (notes() == before).then_some(())
        });
    };

    app.click(&empty(1));
    command(&app, json!({"cmd":"stop"}));
    assert_eq!(notes(), before, "a pointer click only places the cursor");
    mode(false);
    app.double_click(&empty(2));
    assert_eq!(added()["len"], 240);
    undo();

    let mut corner = app.by_id(&id("note.1.select"));
    let [l, _, _, b] = corner.bounds.unwrap();
    let [_, t, r, _] = app.by_id(&id("note.2.select")).bounds.unwrap();
    corner.bounds = Some([l - 3.0, b + 3.0, l - 3.0, b + 3.0]);
    app.drag(&corner, r - l + 6.0, t - b - 6.0);
    app.until("drag selects both notes without a modifier", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id(&id("note.1.select"))?.toggled == Some(true)
            && tree.by_id(&id("note.2.select"))?.toggled == Some(true))
        .then_some(())
    });
    assert_eq!(notes(), before);

    app.key("b");
    mode(true);
    app.shot("draw-mode");
    app.click(&empty(1));
    assert_eq!(added()["len"], 240);
    undo();
    app.click(&app.by_id(&id("roll.pointer")));
    mode(false);
    app.click(&app.by_id(&id("roll.draw")));
    mode(true);
    let from = empty(1);
    app.drag(
        &from,
        empty(2).center().unwrap().0 - from.center().unwrap().0,
        0.0,
    );
    assert!(added()["len"].as_u64().unwrap() > 480);
    undo();
    app.key("b");
    mode(false);

    app.click(&app.by_id(&id("name")));
    app.key("ctrl+a");
    app.type_text("b");
    app.key("Return");
    app.until("typing B renames the clip", 5.0, |_| {
        (by_id(&clips_on(&app, track), clip)["name"] == "b").then_some(())
    });
    mode(false);
    app.resize(800, 500);
    let tool = app.until("both tools visible at the minimum size", 5.0, |a| {
        let tree = a.tree();
        let pointer = tree.by_id(&id("roll.pointer"))?;
        let draw = tree.by_id(&id("roll.draw"))?;
        (a.client_contains(pointer.bounds?, tree.pixels_per_point)
            && a.client_contains(draw.bounds?, tree.pixels_per_point)
            && pointer.bounds?[2] <= draw.bounds?[0])
            .then(|| draw.clone())
    });
    app.click(&tool);
    mode(true);
    app.shot("draw-mode-compact");
}
