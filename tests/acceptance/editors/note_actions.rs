use super::*;

#[test]
#[ignore = "opens a piano roll on the private display"]
fn ci_edit_selected_notes() {
    let app = App::start(Opts::default());
    let track = keys_track(&app);
    let add = |cmd| command(&app, cmd);
    add(
        json!({"cmd":"add_clip","track":track,"name":"Phrase","notes":[
            {"start":560,"len":400,"pitch":60,"vel":80,"prob":0.5,"ratchet":2},
            {"start":1520,"len":400,"pitch":62,"vel":100},
            {"start":2480,"len":240,"pitch":64,"vel":90}
        ]}),
    );
    add(json!({"cmd":"add_scene","name":"Intro"}));
    add(json!({"cmd":"set_scene_clip","track":track,"clip":1,"scene":2}));
    let notes = || by_id(&clips_on(&app, track), 1)["notes"].clone();
    let before = notes();
    let click = |id: &str| app.click(&app.by_id(id));
    let undo = |edit: &str| {
        // The project can advance while the closing dialog still owns the keyboard.
        let name = format!("Undo {edit}");
        app.until(&name, 5.0, |a| {
            let tree = a.tree();
            let button = tree.by_id("history.undo")?;
            (!button.disabled
                && button.name() == Some(name.as_str())
                && tree.by_id("quantize.apply").is_none()
                && tree.by_id("context.edit.transpose").is_none())
            .then_some(())
        });
        app.key("ctrl+z");
    };
    click("scenes.cell.2.0.select");
    let note = |id| format!("clip.1.note.{id}.select");
    let selected = |ids: &[u32]| {
        app.until("the selected notes are visible", 5.0, |app| {
            let tree = app.tree();
            ids.iter()
                .all(|&id| {
                    tree.by_id(&note(id))
                        .is_some_and(|n| n.toggled == Some(true))
                })
                .then_some(())
        });
    };
    click(&note(1));
    app.click_with(&app.by_id(&note(2)), "shift");
    selected(&[1, 2]);
    app.right_click(&app.by_id(&note(1)));
    app.by_id("context.edit.duplicate");
    app.by_id("context.edit.transpose");
    app.by_id("context.remove");
    click("context.edit.quantize");
    app.by_id("quantize.strength");
    app.shot("quantize-notes");
    app.key("Return");
    app.until(
        "the starts and ends moved three quarters toward the grid",
        5.0,
        |_| {
            let n = notes();
            (by_id(&n, 1)["start"] == 500
                && by_id(&n, 1)["len"] == 460
                && by_id(&n, 2)["start"] == 1460
                && by_id(&n, 2)["len"] == 460
                && by_id(&n, 3) == by_id(&before, 3))
            .then_some(())
        },
    );
    undo("Quantize notes");
    app.until("one undo restored both original notes", 5.0, |_| {
        (notes() == before).then_some(())
    });
    selected(&[1, 2]);
    app.right_click(&app.by_id(&note(2)));
    app.hover(&app.by_id("context.edit.transpose"));
    click("context.edit.semitone_down");
    app.until("the submenu transposed both notes once", 5.0, |_| {
        let n = notes();
        (by_id(&n, 1)["pitch"] == 59
            && by_id(&n, 2)["pitch"] == 61
            && by_id(&n, 3) == by_id(&before, 3))
        .then_some(())
    });
    undo("Transpose notes");
    app.until("Undo restored the pitches", 5.0, |_| {
        (notes() == before).then_some(())
    });
    selected(&[1, 2]);
    app.key("ctrl+d");
    selected(&[4, 5]);
    let copies = notes();
    for (source, copy) in [(1, 4), (2, 5)] {
        let mut expected = by_id(&before, source).clone();
        expected["id"] = json!(copy);
        expected["start"] = json!(expected["start"].as_u64().unwrap() + 1360);
        assert_eq!(by_id(&copies, copy), &expected);
    }
    app.key("ctrl+up");
    app.until("only the copies transposed", 5.0, |_| {
        let n = notes();
        (by_id(&n, 4)["pitch"] == 61
            && by_id(&n, 5)["pitch"] == 63
            && by_id(&n, 1) == by_id(&before, 1)
            && by_id(&n, 2) == by_id(&before, 2))
        .then_some(())
    });
    app.key("ctrl+shift+down");
    app.until("both copies moved down an octave", 5.0, |_| {
        let n = notes();
        (by_id(&n, 4)["pitch"] == 49 && by_id(&n, 5)["pitch"] == 51).then_some(())
    });
    app.key("Delete");
    app.until("Delete removed only the two copies", 5.0, |_| {
        (notes() == before).then_some(())
    });

    click(&note(1));
    selected(&[1]);
    app.key("ctrl+u");
    app.by_id("quantize.apply");
    app.key("Delete");
    app.key("Escape");
    app.until("cancelling never commits or deletes", 5.0, |app| {
        (app.tree().by_id("quantize.apply").is_none() && notes() == before).then_some(())
    });
    click("menu.edit");
    click("menu.edit.quantize");
    click("quantize.grid");
    click("quantize.grid.320");
    click("quantize.starts");
    click("quantize.apply");
    app.until("only the chosen start snapped to a triplet", 5.0, |_| {
        let n = notes();
        (by_id(&n, 1)["start"] == 620
            && by_id(&n, 1)["len"] == 400
            && by_id(&n, 2) == by_id(&before, 2))
        .then_some(())
    });
    undo("Quantize notes");
    app.until("one undo restored the start", 5.0, |_| {
        (notes() == before).then_some(())
    });
    selected(&[1]);
    app.key("ctrl+u");
    app.by_id("quantize.apply");
    add(json!({"cmd":"move_notes","clip":1,"ids":[1],"ticks":40,"semitones":0}));
    app.until("a changed note retired the old draft", 5.0, |app| {
        app.tree().by_id("quantize.apply").is_none().then_some(())
    });
    assert_eq!(by_id(&notes(), 1)["start"], 600);

    // Opening Automation without any lane keeps the roll selection for the return trip.
    let saved = notes();
    click(&note(1));
    selected(&[1]);
    click("clip.1.automation");
    app.until("Automation is active", 5.0, |a| {
        (a.tree().by_id("clip.1.automation")?.toggled == Some(true)).then_some(())
    });
    app.key("Delete");
    add(json!({"cmd":"stop"}));
    assert_eq!(notes(), saved, "Delete cannot reach hidden notes");
    click("menu.edit");
    for id in ["duplicate", "quantize", "transpose", "delete"] {
        assert!(app.by_id(&format!("menu.edit.{id}")).disabled, "{id}");
    }
    app.key("Escape");
    click("clip.1.roll");
    selected(&[1]);
    assert_eq!(notes(), saved);
}
