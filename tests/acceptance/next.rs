//! Transport and the ask line's text focus.
use crate::app::{App, Opts};

fn playing(app: &App) -> bool {
    app.get("/api/project").1["performance"]["playing"]
        .as_bool()
        .expect("project transport state")
}

fn ask_has_focus(app: &App) -> bool {
    let tree = app.tree();
    tree.focused
        .and_then(|index| tree.nodes.get(index))
        .and_then(|node| node.id.as_deref())
        == Some("ask.input")
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_transport_by_id() {
    let app = App::start(Opts::default());
    let play = app.by_id("transport.play");
    assert_eq!(play.role, "Button");
    assert!(!playing(&app));
    app.click(&play);
    app.until("the project transport starts", 5.0, |app| {
        playing(app).then_some(())
    });
    let position = app.by_id("transport.position");
    let start = position.name().expect("displayed playhead position");
    app.until("the playhead advances", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("transport.position")?.name()? != start).then_some(())
    });

    app.key("ctrl+k");
    app.until("the ask line has keyboard focus", 5.0, |app| {
        ask_has_focus(app).then_some(())
    });
    app.type_text("a b");
    app.until("Space enters text in the ask line", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("ask.input")?.value.as_deref() == Some("a b")).then_some(())
    });
    assert!(playing(&app), "Space in the ask line stopped playback");
    app.key("Escape");
    app.until("the ask line releases focus", 5.0, |app| {
        (!ask_has_focus(app)).then_some(())
    });
    app.key("Space");
    app.until("Space outside a text field stops playback", 5.0, |app| {
        (!playing(app)).then_some(())
    });

    assert_eq!(app.by_id("ask.input").value.as_deref(), Some("a b"));
    let play_bounds = app.by_id("transport.play").bounds;
    let old_epoch = app.get("/api/project").1["epoch"].as_u64().unwrap();
    let (status, reply) = app.post("/api/projects/new", serde_json::json!({}));
    assert_eq!(status, 200, "{reply}");
    let project = app.get("/api/project").1;
    let new_epoch = project["epoch"].as_u64().unwrap();
    assert_ne!(old_epoch, new_epoch);
    assert_eq!(project["performance"]["playing"], false);

    // Take Play from the frame that cleared the previous project's draft.
    let play = app.until("the replacement project reaches the window", 5.0, |app| {
        let tree = app.tree();
        if tree.by_id("ask.input")?.value.as_deref() != Some("") {
            return None;
        }
        tree.by_id("transport.play").cloned()
    });
    assert_eq!(play.bounds, play_bounds, "project activity moved Play");
    app.click(&play);
    app.until(
        "the first click plays the replacement project",
        5.0,
        |app| {
            let project = app.get("/api/project").1;
            (project["epoch"] == new_epoch && project["performance"]["playing"] == true)
                .then_some(())
        },
    );
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_window_state() {
    let app = App::start(Opts::default());
    assert_eq!(app.by_id("view.scenes").toggled, Some(true));
    for name in ["timeline", "scenes", "stage", "studio"] {
        let id = format!("view.{name}");
        if matches!(name, "timeline" | "scenes") {
            app.key("Tab");
        } else {
            app.click(&app.by_id(&id));
        }
        app.until(&format!("{id} selected"), 10.0, |app| {
            (app.tree().by_id(&id)?.toggled == Some(true)).then_some(())
        });
        app.shot(name);
    }

    app.click(&app.by_id("view.timeline"));
    let panels = [
        ("layout.panel.browser", "panel.browser.resize", 44.0, 0.0),
        ("layout.panel.band", "panel.band.resize", -36.0, 0.0),
        ("layout.panel.detail", "panel.detail.resize", 0.0, -48.0),
    ];
    for (_, id, dx, dy) in panels {
        let splitter = app.by_id(id);
        assert_eq!(splitter.role, "Splitter");
        let (x, y) = splitter.center().expect("splitter bounds");
        app.drag(&splitter, dx, dy);
        app.until(&format!("{id} at the dragged position"), 10.0, |app| {
            let (after_x, after_y) = app.tree().by_id(id)?.center()?;
            ((after_x - x - dx).abs() <= 2.0 && (after_y - y - dy).abs() <= 2.0).then_some(())
        });
    }

    // Capture all three after the last drag: the side panels also change the detail width.
    let expanded = panels.map(|(_, id, _, _)| app.by_id(id).bounds.unwrap());
    for (toggle, splitter, _, _) in panels {
        app.click(&app.by_id(toggle));
        app.until(&format!("{toggle} closed"), 10.0, |app| {
            let tree = app.tree();
            (tree.by_id(toggle)?.toggled == Some(false) && tree.by_id(splitter).is_none())
                .then_some(())
        });
    }
    app.restart();
    assert_eq!(
        app.by_id("view.timeline").toggled,
        Some(true),
        "restored view"
    );
    for (toggle, splitter, _, _) in panels {
        assert_eq!(app.by_id(toggle).toggled, Some(false), "{toggle} restored");
        assert!(app.tree().by_id(splitter).is_none());
        app.click(&app.by_id(toggle));
    }
    for ((toggle, id, _, _), before) in panels.into_iter().zip(expanded) {
        app.until(&format!("{id} restored to {before:?}"), 10.0, |app| {
            let tree = app.tree();
            let restored = tree.by_id(id)?.bounds?;
            (tree.by_id(toggle)?.toggled == Some(true)
                && restored
                    .into_iter()
                    .zip(before)
                    .all(|(a, b)| (a - b).abs() <= 2.0))
            .then_some(())
        });
    }
}

#[test]
#[ignore = "opens the component gallery on a virtual display: scripts/acceptance.sh"]
fn ci_next_component_gallery() {
    let app = App::start(Opts::default());
    app.click(&app.by_id("view.studio"));
    assert_eq!(app.fullscreen(), (1920, 1080));
    app.click(&app.by_id("studio.gallery"));
    let play = app.by_id("gallery.play");
    assert_eq!(play.name(), Some("Play"));
    app.click(&play);
    app.until("the sample transport enters play", 5.0, |app| {
        (app.tree().by_id("gallery.play")?.toggled == Some(true)).then_some(())
    });
    assert_eq!(app.by_id("gallery.track.0").toggled, Some(true));
    let lead = app.by_id("gallery.track.8");
    assert_eq!(lead.toggled, Some(false));
    app.click(&lead);
    app.until("the selected colour moves from Kick to Lead", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("gallery.track.0")?.toggled == Some(false)
            && tree.by_id("gallery.track.8")?.toggled == Some(true))
        .then_some(())
    });
    let board = app.tree();
    for (id, name) in [
        ("gallery.avatar", "Drummer"),
        ("gallery.status", "Writing"),
        ("gallery.format", "LV2"),
        ("gallery.mute", "Mute"),
        ("gallery.solo", "Solo"),
        ("gallery.arm", "Record arm"),
        ("gallery.power", "Power"),
        ("gallery.editor", "Open editor"),
    ] {
        let control = board.by_id(id).unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(control.name(), Some(name));
    }
    let icon = board.by_id("gallery.mute").unwrap();
    let [l, t, r, b] = icon.bounds.unwrap();
    assert!(((r - l) - (b - t)).abs() <= 1.0, "round icon control");
    let [_, top, _, bottom] = board.by_id("gallery.gain").unwrap().bounds.unwrap();
    assert!(
        bottom - top >= 110.0,
        "the sample shows the full fader rail"
    );
    for id in ["gallery.level", "gallery.gain.db", "gallery.caption.level"] {
        assert!(board.by_id(id).is_some(), "missing {id}");
    }
    app.click(icon);
    app.until("muted gallery sample", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("gallery.mute")?.toggled == Some(true)
            && tree.by_id("gallery.level")?.value.as_ref()?.contains("∞"))
        .then_some(())
    });
    app.click(&app.by_id("gallery.mute"));
    app.until("sample meter resumes", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("gallery.mute")?.toggled == Some(false)
            && !tree.by_id("gallery.level")?.value.as_ref()?.contains("∞"))
        .then_some(())
    });
    app.shot("soft-machine-gallery");
    app.click(&app.by_id("gallery.close"));
    assert_eq!(app.by_id("view.studio").toggled, Some(true));
}

#[test]
#[ignore = "drives menus and shortcuts on a virtual display: scripts/acceptance.sh"]
fn ci_window_menus_and_shortcuts() {
    let app = App::start(Opts::default());
    for name in ["file", "edit", "create", "view", "help"] {
        assert!(!app.by_id(&format!("menu.{name}")).disabled);
    }
    app.click(&app.by_id("menu.create"));
    app.click(&app.by_id("menu.create.track"));
    app.until("the created track appears in the project", 5.0, |app| {
        (app.get("/api/project").1["project"]["tracks"]
            .as_array()?
            .len()
            == 1)
            .then_some(())
    });
    app.key("ctrl+z");
    app.until("Undo removes the track", 5.0, |app| {
        app.get("/api/project").1["project"]["tracks"]
            .as_array()?
            .is_empty()
            .then_some(())
    });
    app.click(&app.by_id("menu.edit"));
    app.click(&app.by_id("menu.edit.redo"));
    app.until("Redo restores Track 1", 5.0, |app| {
        (app.get("/api/project").1["project"]["tracks"][0]["name"] == "Track 1").then_some(())
    });
    app.click(&app.by_id("menu.help"));
    app.click(&app.by_id("menu.help.shortcuts"));
    app.by_id("help.edit.undo");
    app.until("the shortcut filter owns keyboard focus", 5.0, |app| {
        let tree = app.tree();
        (tree.nodes.get(tree.focused?)?.id.as_deref() == Some("help.shortcuts.filter"))
            .then_some(())
    });
    app.type_text("library");
    app.until("only matching shortcuts remain", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("help.view.library").is_some() && tree.by_id("help.edit.undo").is_none())
            .then_some(())
    });
    app.shot("filtered-shortcuts");
    app.click(&app.by_id("help.shortcuts.close"));
    // The File button remains in the tree underneath the modal. Wait until hit testing
    // also uses a frame with the sheet closed before sending the one File click.
    let mut dismissed = None;
    let file = app.until(
        "the File button after the shortcut sheet closes",
        5.0,
        |app| {
            let tree = app.tree();
            if tree.by_id("help.shortcuts.filter").is_some() {
                dismissed = None;
                return None;
            }
            let file = tree.by_id("menu.file")?;
            (tree.frame > *dismissed.get_or_insert(tree.frame)
                && !file.disabled
                && file.center().is_some())
            .then(|| file.clone())
        },
    );
    app.click(&file);
    app.click(&app.by_id("menu.file.audio"));
    app.by_id("bounce.start");
    app.click(&app.by_id("menu.file"));
    app.click(&app.by_id("menu.file.setup"));
    app.until("audio setup opens in Studio", 5.0, |app| {
        (app.tree().by_id("view.studio")?.toggled == Some(true)).then_some(())
    });
}
