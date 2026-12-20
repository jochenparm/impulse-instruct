//! Select a scene cell once and edit its notes, steps and automation through the detail panel.
use crate::{
    app::{App, Opts},
    window::command,
};
use serde_json::{Value, json};

mod draw;
mod expression;
mod grid_keys;
mod note_actions;

fn by_id(items: &Value, id: u64) -> &Value {
    items
        .as_array()
        .expect("project array")
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("no project item with ID {id}"))
}

fn clips_on(app: &App, track: u64) -> Value {
    let project = crate::producer::project(app);
    by_id(&project["tracks"], track)["clips"].clone()
}

fn keys_track(app: &App) -> u64 {
    command(app, json!({"cmd":"add_track","name":"Keys"}))["created"][0]["track"]
        .as_u64()
        .unwrap()
}

fn open_clip(app: &App, track: u64, name: &str, scene_name: &str) -> u64 {
    let id = command(
        app,
        json!({"cmd":"add_clip","track":track,"name":name,"bars":2,"notes":[
        {"start":480,"len":480,"pitch":60,"vel":80},{"start":1440,"len":480,"pitch":62,"vel":100}]}),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    let scene = command(app, json!({"cmd":"add_scene","name":scene_name}))["created"][0]["scene"]
        .as_u64()
        .unwrap();
    command(
        app,
        json!({"cmd":"set_scene_clip","track":track,"clip":id,"scene":scene}),
    );
    let slot = format!("scenes.cell.{scene}.{track}.select");
    let suffix = format!(" · {name}");
    let cell = app.until("the assigned clip is visible in the scene", 5.0, |a| {
        let tree = a.tree();
        let node = tree.by_id(&slot)?;
        (node.bounds.is_some() && node.name()?.ends_with(&suffix)).then(|| node.clone())
    });
    app.click(&cell);
    id
}

#[test]
#[ignore = "opens the shortcut sheet over a selected note on a private display"]
fn ci_shortcut_sheet_owns_the_keyboard() {
    let app = App::start(Opts::default());
    let track = keys_track(&app);
    let clip = open_clip(&app, track, "Phrase", "Intro");
    let notes = || by_id(&clips_on(&app, track), clip)["notes"].clone();
    let before = notes();
    let note = before[0]["id"].as_u64().unwrap();
    let id = format!("clip.{clip}.note.{note}.select");
    app.click(&app.by_id(&id));
    app.until("note selected", 5.0, |app| {
        (app.tree().by_id(&id)?.toggled == Some(true)).then_some(())
    });

    app.key("F1");
    let focused = |app: &App, id: &str| {
        let tree = app.tree();
        (tree.nodes.get(tree.focused?)?.id.as_deref() == Some(id)).then_some(())
    };
    app.until("Help filter focused", 5.0, |app| {
        focused(app, "help.shortcuts.filter")
    });
    app.key("Tab");
    app.until("Help Close button focused", 5.0, |app| {
        focused(app, "help.shortcuts.close")
    });
    app.key("Delete");
    app.click(&app.by_id("help.shortcuts.filter"));
    app.key("ctrl+k");
    app.type_text("library");
    app.until("Help keeps the text after Ctrl+K", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("help.shortcuts.filter")?.value.as_deref() == Some("library")
            && tree.by_id("help.view.library").is_some()
            && tree.by_id("help.edit.undo").is_none())
        .then_some(())
    });
    assert_eq!(
        notes(),
        before,
        "Delete behind Help changed the selected note"
    );

    app.click(&app.by_id("help.shortcuts.close"));
    app.until("the selected note is back in the editor", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("help.shortcuts.filter").is_none() && tree.by_id(&id)?.toggled == Some(true))
            .then_some(())
    });
    app.key("Delete");
    app.until("Delete removes only the selected note", 5.0, |_| {
        (notes().as_array()?.as_slice() == &before.as_array()?[1..]).then_some(())
    });
}

#[test]
#[ignore = "drives the piano roll on a virtual display: scripts/acceptance.sh"]
fn ci_piano_roll_key_and_chords() {
    let app = App::start(Opts {
        script: Some(json!({
            "heard": ["set the tempo to ninety seven"],
            "producer": [
                { "calls": [["set_tempo", { "bpm": 97 }]] },
                { "text": "The tempo is 97." }
            ]
        })),
        ..Opts::default()
    });
    let (_, screen_height) = app.fullscreen();
    let track = keys_track(&app);
    let clip = open_clip(&app, track, "Phrase", "Verse");
    let id = |suffix: &str| format!("clip.{clip}.{suffix}");
    let notes = |a: &App| {
        by_id(&clips_on(a, track), clip)["notes"]
            .as_array()
            .unwrap()
            .clone()
    };
    let original = notes(&app);

    // Give the roll the space of the expanded Detail, with a full octave
    // visible so the root, other scale rows and chromatic rows can be compared.
    let splitter = app.by_id("panel.detail.resize");
    let height = f64::from(screen_height) / app.tree().pixels_per_point;
    let desired_top = height * 0.55;
    let (_, top) = splitter.center().unwrap();
    if top > desired_top {
        app.drag(&splitter, 0.0, desired_top - top);
    }
    app.until(
        "at least an octave visible in the expanded roll",
        5.0,
        |a| {
            let tree = a.tree();
            (tree.by_id(&id("roll.pitch.57")).is_some()
                && tree.by_id(&id("roll.pitch.69")).is_some())
            .then_some(())
        },
    );

    app.click(&app.by_id(&id("scale.key")));
    app.click(&app.by_id(&id("scale.root.2")));
    // The conductor can commit the root before the popup closes and the
    // picker is enabled again. Hit-testing also uses the preceding frame.
    let mut closed = None;
    let picker = app.until("the closed key picker shows D natural minor", 5.0, |a| {
        let tree = a.tree();
        let picker = tree.by_id(&id("scale.key"))?;
        if tree.by_id(&id("scale.root.2")).is_some()
            || picker.disabled
            || picker.name() != Some("D Natural minor")
            || crate::producer::project(a)["key"]["root"] != 2
        {
            closed = None;
            return None;
        }
        let bounds = picker.bounds?;
        let previous = closed.replace((tree.frame, bounds))?;
        (tree.frame > previous.0 && bounds == previous.1).then(|| picker.clone())
    });
    app.click(&picker);
    let dorian = app.until("Dorian is available for the selected root", 5.0, |a| {
        a.tree()
            .by_id(&id("scale.mode.dorian"))
            .filter(|node| !node.disabled && node.bounds.is_some())
            .cloned()
    });
    app.click(&dorian);
    let key = json!({"root":2,"scale":"dorian"});
    app.until(
        "the roll distinguishes root, scale and chromatic rows in D Dorian",
        5.0,
        |a| {
            let tree = a.tree();
            let row = |pitch| tree.by_id(&id(&format!("roll.pitch.{pitch}")))?.name();
            (crate::producer::project(a)["key"] == key
                && tree.by_id(&id("scale.fold"))?.toggled == Some(false)
                && row(62)?.ends_with(" · root")
                && row(60)?.ends_with(" · in scale")
                && row(61)?.ends_with(" · outside scale"))
            .then_some(())
        },
    );

    app.shot("piano-roll-d-dorian");

    // Use the gap between the two painted seed notes. The keyboard row supplies
    // the pitch even when folding changes the vertical spacing of the grid.
    let click_pitch = |pitch| {
        let cell = app.until("an empty cell between the seed notes", 5.0, |a| {
            let tree = a.tree();
            let seed = |i: usize| {
                tree.by_id(&id(&format!("note.{}.select", original[i]["id"])))?
                    .bounds
            };
            let right = seed(0)?[2];
            let left = seed(1)?[0];
            let x = right + (left - right) * 0.65;
            let (_, y) = tree.by_id(&id(&format!("roll.pitch.{pitch}")))?.center()?;
            let mut canvas = tree.by_id(&id("note.add"))?.clone();
            let [x0, y0, x1, y1] = canvas.bounds?;
            if left <= right || !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                return None;
            }
            canvas.bounds = Some([x, y, x, y]);
            Some(canvas)
        });
        app.click(&cell);
    };
    app.key("b");
    click_pitch(61);
    let before_chord = app.until("a note is drawn", 5.0, |a| {
        let current = notes(a);
        (current.len() == original.len() + 1).then_some(current)
    });
    assert!(original.iter().all(|n| before_chord.contains(n)));
    let drawn = before_chord.iter().find(|n| !original.contains(n)).unwrap();
    assert_eq!(drawn["pitch"], 60, "C sharp snaps down to C in D Dorian");

    app.click(&app.by_id(&id("scale.fold")));
    app.until("fold hides C sharp and keeps C and D", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id(&id("roll.pitch.61")).is_none()
            && tree.by_id(&id("roll.pitch.60")).is_some()
            && tree.by_id(&id("roll.pitch.62")).is_some()
            && tree.by_id(&id("scale.fold"))?.toggled == Some(true))
        .then_some(())
    });
    assert_eq!(
        notes(&app),
        before_chord,
        "fold changes only the visible rows"
    );
    app.click(&app.by_id(&id("chord")));
    app.click(&app.by_id(&id("chord.minor")));
    click_pitch(62);
    let stamped = app.until("the stamp adds three notes", 5.0, |a| {
        let current = notes(a);
        (current.len() == before_chord.len() + 3).then_some(current)
    });
    assert!(before_chord.iter().all(|n| stamped.contains(n)));
    let mut pitches = Vec::new();
    for note in stamped.iter().filter(|n| !before_chord.contains(n)) {
        assert_eq!(note["start"], drawn["start"]);
        assert_eq!(note["len"], drawn["len"]);
        pitches.push(note["pitch"].as_u64().unwrap());
    }
    pitches.sort_unstable();
    assert_eq!(
        pitches,
        [62, 65, 69],
        "D minor has a minor third and a fifth"
    );
    app.shot("piano-roll-folded-d-minor-chord");
    app.key("ctrl+z");
    app.until("one Undo removes exactly the stamped triad", 5.0, |a| {
        (notes(a) == before_chord && crate::producer::project(a)["key"] == key).then_some(())
    });
    app.click(&app.by_id(&id("scale.key")));
    app.click(&app.by_id(&id("scale.root.none")));
    app.until(
        "clearing the project key restores chromatic rows",
        5.0,
        |a| {
            let tree = a.tree();
            (crate::producer::project(a)["key"].is_null()
                && tree.by_id(&id("roll.pitch.61")).is_some()
                && tree.by_id(&id("scale.fold"))?.disabled)
                .then_some(())
        },
    );
    assert_eq!(notes(&app), before_chord);

    app.resize(800, 500);
    let length = app.by_id(&id("length")).bounds.unwrap();
    let edge = app.by_id("panel.detail.resize").bounds.unwrap()[2];
    assert!(
        length[2] <= edge,
        "the loop length must fit beside the name"
    );
    app.shot("clip-roll-minimum");
    app.click(&app.by_id(&id("pitch.tools")));
    app.by_id(&id("pitch.done"));
    let undo = app.by_id("history.undo");
    app.key("ctrl+z");
    app.key("Tab");
    let dialog = app.until("Tab focuses a control in Pitch tools", 5.0, |a| {
        let tree = a.tree();
        let focused = tree.nodes.get(tree.focused?)?.id.as_deref()?;
        (focused.starts_with(&id("scale."))
            || focused == id("chord")
            || focused == id("pitch.done"))
        .then_some(tree)
    });
    assert_eq!(dialog.by_id("view.scenes").unwrap().toggled, Some(true));
    assert_eq!(dialog.by_id("history.undo").unwrap().label, undo.label);
    assert!(crate::producer::project(&app)["key"].is_null());
    app.click(&app.by_id(&id("chord")));
    app.click(&app.by_id(&id("chord.major")));
    app.shot("compact-pitch-tools");
    let original_tempo = crate::producer::tempo(&app);
    let modal_f9 = app.hold("F9");
    assert!(
        app.tree().by_id("ask.listening").is_none(),
        "Talk captured F9 in the dialog"
    );
    app.click(&app.by_id(&id("pitch.done")));
    app.until("Pitch tools to close with F9 still held", 5.0, |a| {
        a.tree().by_id(&id("pitch.done")).is_none().then_some(())
    });
    click_pitch(62);
    let compact = app.until("the compact pitch chooser stamps D major", 5.0, |a| {
        let current = notes(a);
        (current.len() == before_chord.len() + 3).then_some(current)
    });
    assert!(before_chord.iter().all(|note| compact.contains(note)));
    let mut pitches: Vec<_> = compact
        .iter()
        .filter(|note| !before_chord.contains(note))
        .map(|note| note["pitch"].as_u64().unwrap())
        .collect();
    pitches.sort_unstable();
    assert_eq!(pitches, [62, 66, 69]);

    app.speak(&crate::sound::sine(220.0, 0.5));
    assert!(
        app.tree().by_id("ask.listening").is_none(),
        "Talk inherited the modal's F9 hold"
    );
    drop(modal_f9);
    assert_eq!(crate::producer::tempo(&app), original_tempo);

    let fresh_f9 = app.hold("F9");
    app.by_id("ask.listening");
    app.speak(&crate::sound::sine(330.0, 1.0));
    drop(fresh_f9);
    app.until("a fresh F9 press submits the spoken command", 20.0, |a| {
        (crate::producer::tempo(a) == Some(97.0)).then_some(())
    });
}

#[test]
#[ignore = "drives the clip editors on a virtual display: scripts/acceptance.sh"]
fn ci_next_clip_editors() {
    let app = App::start(Opts::default());
    let (_, screen_height) = app.fullscreen();
    let track = keys_track(&app);
    let first = open_clip(&app, track, "Question", "Verse");
    command(
        &app,
        json!({"cmd":"set_automation","clip":first,"target":{"id":1},"points":[{"tick":240,"value":0.1},{"tick":960,"value":0.7}]}),
    );
    let untouched_clip = by_id(&clips_on(&app, track), first).clone();
    let id = open_clip(&app, track, "Answer", "Chorus");
    assert_ne!(id, first);
    let selected_clip = |a: &App| {
        let clips = clips_on(a, track);
        assert_eq!(
            clips.as_array().unwrap().len(),
            2,
            "the track keeps both clips"
        );
        assert_eq!(
            by_id(&clips, first),
            &untouched_clip,
            "an edit to the second scene's clip changed the first clip"
        );
        by_id(&clips, id).clone()
    };
    command(
        &app,
        json!({"cmd":"set_automation","clip":id,"target":{"id":1},"points":[{"tick":480,"value":0.2},{"tick":1440,"value":0.8}]}),
    );
    let key = |suffix: &str| format!("clip.{id}.{suffix}");
    let notes = selected_clip(&app)["notes"].as_array().unwrap().clone();
    let select = |note: &Value| app.by_id(&key(&format!("note.{}.select", note["id"])));
    let mut origin = select(&notes[0]);
    let [left, _, _, bottom] = origin.bounds.unwrap();
    let [_, top, right, _] = select(&notes[1]).bounds.unwrap();
    // Start in empty space just outside the two notes; their bounds come from the painted roll.
    origin.bounds = Some([left - 3.0, bottom + 3.0, left - 3.0, bottom + 3.0]);
    {
        let _shift = app.hold("shift");
        app.drag(&origin, right - left + 6.0, top - bottom - 6.0);
    }
    let velocity = app.until(
        "selected notes leave room for keys and Velocity",
        5.0,
        |app| {
            let tree = app.tree();
            let field = tree.by_id("notes.selection.velocity")?;
            let visible = |id: &str| {
                let node = tree.by_id(id)?;
                app.client_contains(node.bounds?, tree.pixels_per_point)
                    .then_some(())
            };
            visible(&key("roll.pitch.57"))?;
            visible(&key("roll.pitch.64"))?;
            visible("notes.selection.velocity")?;
            Some(field.clone())
        },
    );
    app.click(&velocity);
    app.key("ctrl+a");
    app.type_text("80");
    app.key("Return");
    app.until("both selected velocities change together", 5.0, |app| {
        let p = selected_clip(app);
        (p["notes"].as_array()?.len() == 2 && p["notes"].as_array()?.iter().all(|n| n["vel"] == 80))
            .then_some(())
    });
    let mut selected = select(&notes[0]);
    let [left, top, right, bottom] = selected.bounds.unwrap();
    let width = right - left;
    // The midpoint of this note is a snap boundary. Start halfway inside its first step
    // so rounding a screen coordinate to a pixel cannot choose the adjacent step.
    selected.bounds = Some([left, top, left + width / 2.0, bottom]);
    app.drag(&selected, width, 0.0);
    app.until(
        "the two selected notes move by the same two steps",
        5.0,
        |app| {
            let p = selected_clip(app);
            (p["notes"][0]["start"] == 960 && p["notes"][1]["start"] == 1920).then_some(())
        },
    );
    app.shot("clip-roll-selection");

    app.click(&app.by_id(&key("steps")));
    let step = app.by_id(&key("step.1.60"));
    app.click(&step);
    app.until("the painted step writes a sixteenth", 5.0, |app| {
        let p = selected_clip(app);
        p["notes"]
            .as_array()?
            .iter()
            .any(|n| n["start"] == 240 && n["pitch"] == 60 && n["len"] == 240)
            .then_some(())
    });
    app.shot("clip-steps");

    app.click(&app.by_id(&key("automation")));
    let first_point = key("automation.point.480");
    assert_eq!(app.by_id(&first_point).toggled, Some(true));
    let value = app.by_id(&key("automation.point.value"));
    app.click(&value);
    app.key("ctrl+a");
    app.type_text("0.3");
    app.key("Return");
    assert_eq!(
        app.by_id(&first_point).toggled,
        Some(true),
        "an unapplied value keeps the point selected"
    );
    app.click(&app.by_id(&key("automation.point.select")));
    app.click(&app.by_id(&key("automation.point.select.1440")));
    let second_point = key("automation.point.1440");
    assert_eq!(app.by_id(&second_point).toggled, Some(true));
    // The graph selects the point on release, while the old popup is still painted.
    let picker = app.until("the closed point picker shows Point 1440", 5.0, |app| {
        let tree = app.tree();
        let picker = tree.by_id(&key("automation.point.select"))?;
        (picker.bounds.is_some()
            && picker.name() == Some("Point 1440")
            && tree.by_id(&key("automation.point.new")).is_none())
        .then(|| picker.clone())
    });
    app.click(&picker);
    app.click(&app.by_id(&key("automation.point.new")));
    assert_eq!(
        app.by_id(&second_point).toggled,
        Some(false),
        "a new point can share its draft coordinates with an existing point"
    );
    app.click(&app.by_id(&key("automation.graph")));
    app.click(&app.by_id(&key("automation.point.apply")));
    app.until(
        "a new point lands between the same clip's existing values",
        5.0,
        |app| {
            let p = selected_clip(app);
            let points = p["automation"][0]["points"].as_array()?;
            (points.len() == 3
                && points[0]["tick"] == 480
                && points[1]["tick"] == 1440
                && points[2]["tick"].as_u64()?.abs_diff(1920) < 16
                && (points[2]["value"].as_f64()? - 0.5).abs() < 0.05)
                .then_some(())
        },
    );
    app.shot("clip-automation");

    app.click(&app.by_id(&key("roll")));
    // The automation points now own the edit selection. Select both notes in the roll.
    assert_ne!(select(&notes[0]).toggled, Some(true));
    app.click(&select(&notes[0]));
    {
        let _shift = app.hold("shift");
        app.click(&select(&notes[1]));
    }
    app.until("both notes selected in the roll", 5.0, |app| {
        let tree = app.tree();
        notes
            .iter()
            .all(|n| {
                tree.by_id(&key(&format!("note.{}.select", n["id"])))
                    .is_some_and(|node| node.toggled == Some(true))
            })
            .then_some(())
    });
    let original = select(&notes[0]);
    let original_left = original.bounds.unwrap()[0];
    {
        let _shift = app.hold("shift");
        app.scroll_down(&original);
    }
    let panned = app.until("horizontal scrolling moves the notes left", 5.0, |app| {
        let tree = app.tree();
        let node = tree.by_id(original.id.as_deref()?)?;
        (node.bounds?[0] < original_left - 2.0).then(|| node.clone())
    });
    let [left, _, right, _] = panned.bounds.unwrap();
    {
        let _ctrl = app.hold("ctrl");
        app.scroll_down(&panned);
    }
    app.until(
        "continuous wheel zoom changes the painted note width",
        5.0,
        |app| {
            let tree = app.tree();
            let [a, _, b, _] = tree.by_id(original.id.as_deref()?)?.bounds?;
            (b - a < right - left - 2.0).then_some(())
        },
    );
    assert_eq!(by_id(&clips_on(&app, track), first), &untouched_clip);

    // The header renames the clip and sets its length.
    app.click(&app.by_id(&key("name")));
    app.key("ctrl+a");
    app.type_text("Reply");
    app.key("Return");
    app.until("the header renames the clip", 5.0, |app| {
        (selected_clip(app)["name"] == "Reply").then_some(())
    });
    app.click(&app.by_id(&key("length")));
    app.key("ctrl+a");
    app.type_text("4");
    app.key("Return");
    app.until("the header makes the clip four bars long", 5.0, |app| {
        let p = selected_clip(app);
        (p["len"] == 4 * 3840 && p["name"] == "Reply").then_some(())
    });

    // The ruler and note canvas use the same tick origin, independently of the piano keys.
    let anchor_id = key(&format!("note.{}.select", notes[1]["id"]));
    let anchor = app.by_id(&anchor_id).bounds.unwrap();
    let x = (anchor[0] + anchor[2]) / 2.0;
    let width = anchor[2] - anchor[0];
    let mut at = app.by_id(&key("view.ruler"));
    let [_, y, _, bottom] = at.bounds.unwrap();
    at.bounds = Some([x, y, x, bottom]);
    app.scroll_up(&at);
    app.until("the ruler zooms around the pointed note", 5.0, |app| {
        let [a, _, b, _] = app.tree().by_id(&anchor_id)?.bounds?;
        ((a + b - 2.0 * x).abs() < 4.0 && b - a > width + 2.0).then_some(())
    });
    let distance = width / 2.0;
    app.drag(&app.by_id(&key("view.ruler")), -distance, 0.0);
    app.until("dragging the clip ruler scrolls the notes", 5.0, |app| {
        let [a, _, b, _] = app.tree().by_id(&anchor_id)?.bounds?;
        ((a + b) / 2.0 < x - distance * 0.75).then_some(())
    });
    app.shot("clip-ruler");
    // At the smallest Detail height the panel scrolls to the selection's last field.
    let every = "notes.selection.condition.period";
    app.by_id(every);
    app.drag(
        &app.by_id("panel.detail.resize"),
        0.0,
        f64::from(screen_height),
    );
    let bottom = f64::from(screen_height) / app.tree().pixels_per_point;
    app.until("the Detail at its minimum height", 5.0, |app| {
        let top = app.tree().by_id("panel.detail.resize")?.bounds?[1];
        (bottom - top < 110.0).then_some(())
    });
    let header = app.by_id(&key("roll"));
    for _ in 0..3 {
        app.scroll_down(&header);
    }
    let field = app.until("the last note field inside the Detail", 5.0, |app| {
        let tree = app.tree();
        let top = tree.by_id("panel.detail.resize")?.bounds?[3];
        let field = tree.by_id(every)?;
        let [_, field_top, _, field_bottom] = field.bounds?;
        (top <= field_top && field_bottom <= bottom).then(|| field.clone())
    });
    app.click(&field);
    app.key("ctrl+a");
    app.type_text("4");
    app.key("Return");
    app.until("both selected notes play every fourth pass", 5.0, |app| {
        let p = selected_clip(app);
        let ids = [&notes[0]["id"], &notes[1]["id"]];
        let every_fourth = p["notes"]
            .as_array()?
            .iter()
            .filter(|n| ids.contains(&&n["id"]) && n["cond"]["b"] == 4);
        (every_fourth.count() == 2).then_some(())
    });
}

#[test]
#[ignore = "shows published note changes on a private display and clock"]
fn ci_next_roll_ghost_notes() {
    let app = App::start(Opts {
        script: Some(json!({"producer": [
            {"calls": [
                ["move_notes", {"clip":1, "ids":[1], "ticks":480, "semitones":1}],
                ["remove_notes", {"clip":1, "ids":[2]}],
                ["add_notes", {"clip":1, "notes":[{"start":2400, "len":480, "pitch":59}]}]
            ]},
            {"text":"The new notes are ready."}
        ]})),
        ..Opts::default()
    });
    let id = open_clip(&app, keys_track(&app), "Answer", "Verse");
    assert_eq!(id, 1, "the Producer edits the selected clip");
    let note = |n, suffix: &str| format!("clip.{id}.note.{n}.{suffix}");
    let moved = note(1, "select");
    let removed = note(2, "select");
    let added = note(3, "select");
    let original_start = app.by_id(&moved).bounds.unwrap()[0];
    app.click(&app.by_id(&removed));
    app.until("second note selected", 5.0, |app| {
        (app.tree().by_id(&removed)?.toggled == Some(true)).then_some(())
    });
    command(&app, json!({"cmd":"set_tempo","bpm":40}));
    app.click(&app.by_id("transport.play"));
    let bar = app.until("clock moving in the first beat", 8.0, |app| {
        let tree = app.tree();
        let mut position = tree.by_id("transport.position")?.name()?.split('.');
        let bar: u64 = position.next()?.parse().ok()?;
        (position.next()? == "1" && position.next()? != "000").then_some(bar)
    });
    app.key("ctrl+k");
    app.type_text("Prepare a variation on the Keys clip");
    app.key("Return");
    let upcoming = format!("clip.{id}.upcoming");
    let landing = format!("Producer · bar {} · in ", bar + 1);
    let destination = app.until("read-only note changes before the bar", 8.0, |app| {
        let tree = app.tree();
        tree.by_id(&upcoming)?.name()?.strip_prefix(&landing)?;
        let ghost = tree.by_id(&note(1, "preview"))?;
        let bounds = ghost.bounds?;
        assert_eq!(ghost.role, "Label");
        let live = tree.by_id(&moved)?.bounds?;
        assert_eq!(live[0], original_start);
        // The future note starts at the old one's end and is one pitch higher.
        // Compare rows in this frame: the inspector changes their height.
        assert_eq!(bounds[0], live[2]);
        assert!((bounds[3] - live[1]).abs() < 0.01);
        assert!(ghost.name()?.contains("Move C#4 at tick 960"));
        let deletion = tree.by_id(&note(2, "preview"))?;
        assert!(deletion.name()?.contains("Remove"));
        assert_eq!(deletion.bounds, tree.by_id(&removed)?.bounds);
        assert_eq!(tree.by_id(&removed)?.toggled, Some(true));
        assert!(tree.by_id(&note(3, "preview"))?.name()?.contains("Add"));
        assert!(tree.by_id(&added).is_none());
        Some(bounds[0])
    });
    app.shot("piano-roll-prepared-notes");
    app.until("the landing notes replace the ghosts", 8.0, |app| {
        let tree = app.tree();
        (tree.by_id(&upcoming).is_none()
            && tree.by_id(&moved)?.bounds?[0] == destination
            && tree.by_id(&added).is_some()
            && tree.by_id(&removed).is_none()
            && (1..=3).all(|n| tree.by_id(&note(n, "preview")).is_none()))
        .then_some(())
    });
}

/// The note messages for `key` that reached the track's instrument, as the MIDI
/// monitor lists them.
fn track_notes(app: &App, track: u64, key: u64) -> Vec<String> {
    let (_, log) = app.get("/api/midi/monitor?since=0");
    log.as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            e["client"] == kapellmeister::midi::monitor::TRACK_CLIENT
                && e["port"] == track
                && e["dir"] == "out"
                && e["msg"]["key"] == key
        })
        .filter_map(|e| Some(e["msg"]["type"].as_str()?.to_owned()))
        .collect()
}

/// The lowest and highest pitch rows the roll's keyboard shows.
fn pitch_rows(tree: &crate::tree::Tree, clip: u64) -> Option<(u64, u64)> {
    let prefix = format!("clip.{clip}.roll.pitch.");
    let pitches: Vec<u64> = tree
        .nodes
        .iter()
        .filter_map(|n| n.id.as_deref()?.strip_prefix(&prefix)?.parse().ok())
        .collect();
    Some((*pitches.iter().min()?, *pitches.iter().max()?))
}

#[test]
#[ignore = "drives the piano-roll keyboard on a virtual display with the ALSA sequencer"]
fn ci_piano_roll_keyboard() {
    let app = App::start(Opts::default());
    let (_, screen_height) = app.fullscreen();
    let track = keys_track(&app);
    let clip = open_clip(&app, track, "Phrase", "Verse");
    let id = |suffix: &str| format!("clip.{clip}.{suffix}");
    let row = |pitch: u64| id(&format!("roll.pitch.{pitch}"));
    let (low, high) = app.until("the roll opens three rows below its first note", 5.0, |a| {
        let tree = a.tree();
        let value = tree.by_id(&id("roll.keyboard"))?.value.clone()?;
        pitch_rows(&tree, clip).filter(|rows| rows.0 == 57 && value.starts_with("A3 to "))
    });

    // Pull the keys down by six and a half rows: six higher rows come into view.
    let [_, top, _, bottom] = app.by_id(&row(low)).bounds.unwrap();
    // The drag auditions its starting key. Keep it separate from the click and hold below.
    let drag_key = app.by_id(&row(low + 9));
    app.drag(&drag_key, 0.0, (bottom - top) * 6.5);
    let raised = app.until("dragging the keyboard shows higher pitches", 5.0, |a| {
        pitch_rows(&a.tree(), clip).filter(|rows| rows.0 != low)
    });
    assert_eq!(raised, (low + 6, high + 6));

    // A key plays through the track's instrument and draws nothing.
    let pitch = raised.0 + 2;
    let before = by_id(&clips_on(&app, track), clip).clone();
    app.click(&app.by_id(&row(pitch)));
    let played =
        |key| move |a: &App| (track_notes(a, track, key) == ["note_on", "note_off"]).then_some(());
    app.until(
        "the pressed key's note starts and ends on the track",
        5.0,
        played(pitch),
    );
    assert_eq!(by_id(&clips_on(&app, track), clip), &before);

    // Right of a black key, above its middle, the white key above it shows and plays.
    let black = (raised.0..raised.1)
        .find(|p| [1, 3, 6, 8, 10].contains(&(p % 12)))
        .unwrap();
    let mut shoulder = app.by_id(&row(black));
    let [_, top, right, bottom] = shoulder.bounds.unwrap();
    let (x, y) = (right - 2.0, top + (bottom - top) / 4.0);
    shoulder.bounds = Some([x, y, x, y]);
    app.click(&shoulder);
    app.until(
        "the white key's shoulder plays the white key",
        5.0,
        played(black + 1),
    );
    assert!(
        track_notes(&app, track, black).is_empty(),
        "the black key sounded"
    );

    // A held key ends when Detail hides, not when it shows again.
    let held = raised.0 + 4;
    app.drag_then(&app.by_id(&row(held)), 0.0, 0.0, || {
        app.until("the held key sounds", 5.0, |a| {
            (track_notes(a, track, held) == ["note_on"]).then_some(())
        });
        app.key("ctrl+alt+l");
        app.until("hiding Detail ends the held key", 5.0, played(held));
    });
    app.key("ctrl+alt+l");

    for _ in 0..3 {
        app.scroll_down(&app.by_id(&id("roll.keyboard")));
    }
    let lowered = app.until(
        "the wheel over the keyboard shows lower pitches",
        5.0,
        |a| pitch_rows(&a.tree(), clip).filter(|rows| rows.0 < raised.0),
    );
    assert_eq!(
        lowered.1 - lowered.0,
        high - low,
        "the keyboard keeps its rows"
    );

    // For the look: D Dorian in an expanded Detail, then a small window.
    command(
        &app,
        json!({"cmd":"set_key","key":{"root":2,"scale":"dorian"}}),
    );
    let splitter = app.by_id("panel.detail.resize");
    let height = f64::from(screen_height) / app.tree().pixels_per_point;
    let (_, top) = splitter.center().unwrap();
    if top > height * 0.55 {
        app.drag(&splitter, 0.0, height * 0.55 - top);
    }
    let rooted = |a: &App| {
        let tree = a.tree();
        let (low, high) = pitch_rows(&tree, clip)?;
        let names = (low..=high).filter_map(|p| tree.by_id(&row(p))?.name().map(str::to_owned));
        (high - low >= 12 && names.filter(|n| n.ends_with(" · root")).count() >= 1).then_some(())
    };
    app.until("an octave of D Dorian on the keyboard", 5.0, rooted);
    app.shot("roll-keyboard-1920");
    app.resize(800, 500);
    app.until("the keyboard in the small window", 5.0, |a| {
        a.tree().by_id(&id("roll.keyboard")).map(|_| ())
    });
    app.shot("roll-keyboard-800");
}

#[test]
#[ignore = "drives the piano-roll keyboard on a virtual display with the ALSA sequencer"]
fn ci_piano_roll_audition_stays_with_its_project() {
    let app = App::start(Opts::default());
    app.fullscreen();
    // A saved project whose track and clip share the numbers of the one played next.
    let track = keys_track(&app);
    let clip = open_clip(&app, track, "Phrase", "Verse");
    let (status, reply) = app.post("/api/projects/rename", json!({"name": "Other"}));
    assert_eq!(status, 200, "{reply}");
    let (status, reply) = app.post("/api/projects/new", json!({}));
    assert_eq!(status, 200, "{reply}");
    let old_track = format!("track.{track}.select");
    app.until("the new project has no tracks", 5.0, |a| {
        a.tree().by_id(&old_track).is_none().then_some(())
    });
    assert_eq!(keys_track(&app), track);
    assert_eq!(open_clip(&app, track, "Phrase", "Verse"), clip);

    let row = |pitch: u64| format!("clip.{clip}.roll.pitch.{pitch}");
    let held = 60;
    app.drag_then(&app.by_id(&row(held)), 0.0, 0.0, || {
        app.until("the held key sounds", 5.0, |a| {
            (track_notes(a, track, held) == ["note_on"]).then_some(())
        });
        let (status, reply) = app.post("/api/projects/open", json!({"name": "Other"}));
        assert_eq!(status, 200, "{reply}");
        app.until("the held key's clip is gone", 5.0, |a| {
            a.tree().by_id(&row(held)).is_none().then_some(())
        });
    });
    let cell = app.until("the other project's clip", 5.0, |a| {
        let tree = a.tree();
        let suffix = format!(".{track}.select");
        tree.all(|n| {
            n.id.as_deref()
                .is_some_and(|id| id.starts_with("scenes.cell.") && id.ends_with(&suffix))
        })
        .first()
        .map(|n| (*n).clone())
    });
    app.click(&cell);
    // Requests reach the MIDI thread in order: a later key marks the end.
    let marker = 62;
    app.click(&app.by_id(&row(marker)));
    app.until("the marker key starts and ends", 5.0, |a| {
        (track_notes(a, track, marker) == ["note_on", "note_off"]).then_some(())
    });
    assert_eq!(
        track_notes(&app, track, held),
        ["note_on"],
        "the held key's release reached the track of the project opened after it"
    );
}
