//! The new window's top bar in a state like the mock-up's.
use serde_json::json;

use crate::app::{App, Opts};
use crate::window::command;

#[test]
#[ignore = "checks the visual count-in on the MIDI-only clock"]
fn ci_next_count_in_without_audio() {
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        plugins: vec![],
        ..Opts::default()
    });
    app.fullscreen();
    command(&app, json!({"cmd":"add_track","name":"Keys"}));
    command(&app, json!({"cmd":"record","track":0}));
    app.click(&app.by_id("transport.count_in"));
    app.click(&app.by_id("transport.count_in.1"));
    app.until("one bar selected", 5., |a| {
        (a.tree().by_id("transport.count_in")?.value.as_deref() == Some("1 bar")).then_some(())
    });
    app.click(&app.by_id("transport.play"));
    app.until("the visual count before the MIDI clock starts", 4., |a| {
        let tree = a.tree();
        let beat = tree.by_id("transport.count_in.progress")?.name()?;
        (beat.starts_with("Bar 1 of 1, beat ") && tree.by_id("transport.position").is_none())
            .then_some(())
    });
    app.until("the song advances after the count", 5., |a| {
        let tree = a.tree();
        (tree.by_id("transport.count_in.progress").is_none()
            && tree.by_id("transport.position")?.name()? != "1.1.000")
            .then_some(())
    });
    app.click(&app.by_id("transport.stop"));
}

#[test]
#[ignore = "checks the metronome on a private display and audio output"]
fn ci_next_metronome() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    app.fullscreen();
    let toggle = "transport.metronome";
    let count = "transport.count_in";
    let progress = "transport.count_in.progress";
    assert_eq!(app.by_id(toggle).toggled, Some(false));
    app.hover(&app.by_id(toggle));
    app.by_id("transport.metronome.volume");
    app.by_id("transport.metronome.accent");
    app.shot("metronome-settings");
    app.click(&app.by_id(toggle));
    app.until("monitor click enabled", 5., |a| {
        (a.tree().by_id(toggle)?.toggled == Some(true)).then_some(())
    });
    app.click(&app.by_id(count));
    app.click(&app.by_id("transport.count_in.2"));
    app.until("two bars selected", 5., |a| {
        (a.tree().by_id(count)?.value.as_deref() == Some("2 bars")).then_some(())
    });
    // Nothing else produces sound. Ordinary playback skips the count.
    let recorder = app.start_recording();
    app.click(&app.by_id("transport.play"));
    app.until("the second beat with no count-in", 5., |a| {
        let tree = a.tree();
        assert!(tree.by_id(progress).is_none());
        (!tree
            .by_id("transport.position")?
            .name()?
            .starts_with("1.1."))
        .then_some(())
    });
    app.click(&app.by_id("transport.stop"));
    assert!(crate::sound::peak(&recorder.finish()) > 0.01);
    app.click(&app.by_id(toggle));
    command(&app, json!({"cmd":"add_track","name":"Keys"}));
    command(&app, json!({"cmd":"record","track":0}));
    let recorder = app.start_recording();
    app.click(&app.by_id("transport.play"));
    app.by_id(progress);
    app.shot("metronome-count-in");
    app.until("the second bar of the count-in", 6., |a| {
        (a.tree().by_id(progress)?.name()?.starts_with("Bar 2 of 2")).then_some(())
    });
    assert!(crate::sound::peak(&recorder.finish()) > 0.01);
    app.click(&app.by_id("transport.stop"));
    app.until("stopping cancels the count", 5., |a| {
        let tree = a.tree();
        (tree.by_id(progress).is_none() && tree.by_id("transport.stop")?.toggled == Some(true))
            .then_some(())
    });
    app.resize(800, 500);
    app.right_click(&app.by_id(toggle));
    app.by_id("transport.metronome.accent");
    assert_eq!(app.by_id("transport.count_in.2").toggled, Some(true));
    app.shot("metronome-minimum");
    app.click(&app.by_id("transport.count_in.1"));
    app.until("one bar selected in the compact transport", 5., |a| {
        (a.tree().by_id("transport.count_in.1")?.toggled == Some(true)).then_some(())
    });
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_top_bar() {
    let app = App::start(Opts {
        script: Some(json!({ "producer": [
            { "calls": [["set_mix", { "track": 2, "gain": 0.7 }]] },
            { "text": "Darker bass." },
        ] })),
        ..Opts::default()
    });
    let names = ["Kick", "Hats", "Bass", "Chords", "Lead", "Voice"];
    let mut cmds: Vec<_> = names
        .iter()
        .map(|n| json!({"cmd": "add_track", "name": n}))
        .collect();
    cmds.extend(
        ["Intro", "Build", "Drop", "Break", "Outro"]
            .iter()
            .map(|n| json!({"cmd": "add_scene", "name": n})),
    );
    command(&app, json!({"label": "Set up the night", "cmds": cmds}));
    app.until("setup is undoable without a chip", 5.0, |app| {
        let tree = app.tree();
        let undo = tree.by_id("history.undo")?.name()?;
        (undo.contains("Set up the night")
            && tree.by_id("history.older").is_some()
            && !tree.nodes.iter().any(|n| {
                n.id.as_deref()
                    .is_some_and(|id| id.starts_with("history.step."))
            }))
        .then_some(())
    });
    app.shot("top-bar-fresh");
    app.click(&app.by_id("history.older"));
    app.until("the complete history includes setup", 5.0, |app| {
        app.tree()
            .nodes
            .iter()
            .any(|n| {
                n.id.as_deref()
                    .is_some_and(|id| id.starts_with("history.older."))
                    && n.name() == Some("API: Set up the night")
            })
            .then_some(())
    });
    app.key("Escape");
    app.until("history menu closed", 5.0, |app| {
        (!app.tree().nodes.iter().any(|n| {
            n.id.as_deref()
                .is_some_and(|id| id.starts_with("history.older."))
        }))
        .then_some(())
    });
    for (track, color) in [0, 2, 7, 6, 8, 10].into_iter().enumerate() {
        command(
            &app,
            json!({"cmd": "set_track_color", "track": track, "color": color}),
        );
    }
    command(&app, json!({"cmd": "set_tempo", "bpm": 124}));
    command(&app, json!({"cmd": "set_swing", "swing": 0.54}));
    app.key("ctrl+k");
    app.type_text("make the bass darker\n");
    app.until("the Producer's step and reply", 10.0, |app| {
        let tree = app.tree();
        let reply = tree.by_id("ask.status")?.name()? == "Darker bass.";
        let agent = tree.all(|n| {
            n.id.as_deref()
                .is_some_and(|i| i.starts_with("history.step."))
                && n.value.as_deref() == Some("agent step, current")
        });
        (reply && !agent.is_empty()).then_some(())
    });
    app.by_id("log.open");
    app.by_id("project.menu");
    let readout = app.by_id("engine.status");
    let name = readout.name().unwrap();
    assert!(name.starts_with("Load ") && name.contains('%'), "{name}");
    assert!(!name.contains("Hz") && !name.contains("frames"), "{name}");
    assert!(app.tree().by_id("spend.model").is_none());
    let spent = app.by_id("spend.session");
    assert_eq!(spent.value.as_deref(), Some("$0.000"));
    let detail = "Spent this session $0.000 of $0.50";
    assert_eq!(spent.name(), Some(detail));
    app.hover(&spent);
    app.until("the budget on hover", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("spend.detail")?.name()? == detail).then_some(())
    });
    app.shot("top-bar-spend");
    app.hover(&app.by_id("log.open"));
    // A control reports its whole rectangle, also where the bar cuts it off.
    // The bar's frame (outer margin, hairline, inner margin: 10 points) lies
    // between its second row and the panels below, so a control that reaches
    // into it is cut. Each keeps the kit's button height (tokens::BUTTON_HEIGHT).
    app.expand_rail("browser");
    app.expand_rail("band");
    let below = app.by_id("panel.browser.resize").bounds.unwrap()[1];
    for id in [
        "history.undo",
        "log.open",
        "layout.panel.band",
        "layout.panel.browser",
    ] {
        let [_, top, _, bottom] = app.by_id(id).bounds.unwrap();
        assert!(bottom - top >= 34.0, "{id} is {} tall", bottom - top);
        assert!(
            bottom <= below - 10.0 + 0.5,
            "{id} ends at {bottom}, into the bar's frame above {below}"
        );
    }
    app.fullscreen();
    app.shot("top-bar");
    let tabs = ["view.scenes", "view.timeline", "view.stage", "view.studio"];
    let wide = tabs.map(|id| app.by_id(id).bounds.unwrap());

    // At the smallest window the app allows, the ask line keeps a field to
    // type in, beside the tiles, and its hold-to-talk inside the window.
    app.resize(800, 500);
    let tree = app.tree();
    let bounds = |id| {
        tree.by_id(id)
            .and_then(|n| n.bounds)
            .unwrap_or_else(|| panic!("{id} is not shown"))
    };
    let [left, _, right, _] = bounds("ask.input");
    assert!(
        right - left >= 64.0,
        "the ask field is {} wide",
        right - left
    );
    assert!(
        bounds("transport.tempo")[2] < left,
        "the ask field covers the tempo"
    );
    let talk = bounds("ask.talk");
    assert!(
        talk[0] >= right && talk[2] <= 800.0,
        "hold-to-talk at {talk:?}"
    );
    let current = tree
        .nodes
        .iter()
        .find(|n| n.value.as_deref() == Some("agent step, current"))
        .and_then(|n| n.bounds)
        .expect("current edit visible at minimum width");
    assert!(bounds("history.older")[2] < current[0]);
    assert!(
        current[2] < bounds("spend.session")[0],
        "current edit at {current:?}"
    );
    // The meter pair stays whole beside the line: its denominator is a
    // picker of usable size that ends before the gap ahead of the line (24
    // points) and the line's margin (12), and picking in it changes the
    // project's time signature. The card keeps its mark, which names it.
    let picker = bounds("transport.meter.denominator");
    assert!(
        picker[2] - picker[0] >= 18.0
            && picker[3] - picker[1] >= 18.0
            && picker[2] + 24.0 + 12.0 <= left,
        "the denominator at {picker:?}, the field from {left}"
    );
    assert!(bounds("transport.meter.numerator")[2] < picker[0]);
    let card = tree.by_id("project.menu").unwrap();
    assert!(card.name().unwrap().starts_with("Untitled"), "{card:?}");
    app.click(&app.by_id("transport.meter.denominator"));
    let eighth = app.until("the denominators to pick from", 5.0, |app| {
        app.tree().by_id("transport.meter.denominator.8").cloned()
    });
    app.click(&eighth);
    app.until("the project in 4/8", 5.0, |app| {
        let tempo = &app.get("/api/project").1["project"]["tempo"];
        (tempo["num"] == 4 && tempo["den"] == 8).then_some(())
    });
    app.shot("top-bar-800");

    // The row may wrap between tabs; every tab keeps its full-size label and hit target.
    for width in [800, 960] {
        if width == 960 {
            app.resize(width, 720);
            app.shot("top-bar-960");
        }
        let tree = app.tree();
        let left = tree
            .by_id("panel.browser.resize")
            .unwrap()
            .center()
            .unwrap()
            .0;
        let right = tree.by_id("panel.band.resize").unwrap().center().unwrap().0;
        for (id, full) in tabs.into_iter().zip(wide) {
            let b = tree.by_id(id).unwrap().bounds.unwrap();
            assert!(
                b[0] >= left
                    && b[2] <= right
                    && (b[2] - b[0] - (full[2] - full[0])).abs() < 1.0
                    && (b[3] - b[1] - (full[3] - full[1])).abs() < 1.0,
                "{id} in a {width}-point window: {b:?}, wide bounds {full:?}"
            );
        }
        app.click(&app.by_id("view.studio"));
        app.until("Studio opens from the tab row", 5.0, |app| {
            (app.tree().by_id("view.studio")?.toggled == Some(true)).then_some(())
        });
        app.click(&app.by_id("view.scenes"));
        app.until("Scenes opens from the tab row", 5.0, |app| {
            (app.tree().by_id("view.scenes")?.toggled == Some(true)).then_some(())
        });
    }
}
