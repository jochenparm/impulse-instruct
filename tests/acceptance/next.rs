//! Transport and the ask line's text focus.
use crate::app::{App, Opts};
use crate::tree::{Node, Tree};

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

fn shows_shortcut(tree: &Tree, query: &str, expected: &str) -> bool {
    tree.by_id("help.shortcuts.filter")
        .and_then(|filter| filter.value.as_deref())
        == Some(query)
        && tree.by_id(expected).is_some()
        && tree.by_id("help.edit.undo").is_none()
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
    crate::producer::submit(
        &app,
        serde_json::json!([{"cmd":"add_track","name":"Panel test"}]),
    );
    app.click(&app.by_id("track.0.select"));
    app.expand_rail("browser");
    app.expand_rail("band");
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
    // restart kills the process without a normal window close.
    app.until("the resized and closed panels saved", 5.0, |app| {
        let bytes = std::fs::read(app.dir.join("data/window.json")).ok()?;
        let state: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        (state["view"] == "timeline"
            && state["detail_height"].is_number()
            && ["browser", "band", "detail"]
                .iter()
                .all(|key| state[*key] == false))
        .then_some(())
    });
    app.restart();
    assert_eq!(
        app.by_id("view.timeline").toggled,
        Some(true),
        "restored view"
    );
    for (toggle, splitter, _, _) in panels {
        assert_eq!(app.by_id(toggle).toggled, Some(false), "{toggle} restored");
        assert!(app.tree().by_id(splitter).is_none());
        if toggle == "layout.panel.detail" {
            assert!(
                app.by_id(toggle).disabled,
                "Detail needs a selected track or clip"
            );
            app.click(&app.by_id("track.0.select"));
        } else {
            app.click(&app.by_id(toggle));
        }
        // The next click depends on the new layout, especially the track under Detail.
        app.by_id(splitter);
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
    app.fullscreen();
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
    let sheet = |app: &App| {
        let tree = app.tree();
        let top = tree.by_id("help.shortcuts.filter")?.bounds?[1];
        let bottom = tree.by_id("help.shortcuts.close")?.bounds?[3];
        Some((top, bottom))
    };
    let (top, bottom) = app.until("the full shortcut sheet", 5.0, sheet);
    assert_shortcuts_fit(&app.tree());
    app.shot("keyboard-shortcuts");
    app.type_text("library");
    app.until("only matching shortcuts remain", 5.0, |app| {
        let tree = app.tree();
        (shows_shortcut(&tree, "library", "help.view.library")
            && tree.by_id("help.view.library_search").is_some()
            && tree.by_id("help.view.search").is_some())
        .then_some(())
    });
    app.until(
        "the filtered sheet shrinks below its stationary search field",
        5.0,
        |app| {
            let (filtered_top, filtered_bottom) = sheet(app)?;
            ((filtered_top - top).abs() <= 2.0 && filtered_bottom < bottom - 30.0).then_some(())
        },
    );
    app.shot("filtered-shortcuts");
    for (query, expected) in [
        ("Ask", "help.view.ask"),
        ("Ctrl+K", "help.view.ask"),
        ("push-to-talk", "help.view.talk"),
        ("F9", "help.view.talk"),
        ("Ctrl+F", "help.view.library_search"),
        ("Search the library", "help.view.search"),
        ("Slash", "help.view.search"),
        ("/", "help.view.search"),
    ] {
        app.key("ctrl+a");
        app.type_text(query);
        app.until(&format!("{query} finds {expected}"), 5.0, |app| {
            shows_shortcut(&app.tree(), query, expected).then_some(())
        });
    }
    app.key("ctrl+a");
    app.key("BackSpace");
    let restored = app.until(
        "the full shortcut list returns after clearing the filter",
        5.0,
        full_sheet,
    );
    assert_shortcuts_fit(&restored);
    scroll_shortcuts_at_minimum_size(&app);
    let close = settled_shortcut(&app, "Close to settle after resizing", |tree| {
        tree.by_id("help.shortcuts.close")
    });
    app.click(&close);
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
        let tree = app.tree();
        (tree.by_id("view.studio")?.toggled == Some(true)
            && tree.by_id("studio.audio")?.toggled == Some(true)
            && tree.by_id("studio.audio.output").is_some())
        .then_some(())
    });
}

fn assert_shortcuts_fit(tree: &crate::tree::Tree) {
    let top = tree.by_id("help.shortcuts.filter").unwrap().bounds.unwrap()[3];
    let bottom = tree.by_id("help.shortcuts.close").unwrap().bounds.unwrap()[1];
    // AccessKit can report document bounds even for rows below the viewport.
    assert!(tree.by_id("help.view.play_stop").is_some());
    assert!(tree.by_id("help.view.search").is_some());
    for action in [
        "select", "narrow", "widen", "snap", "earlier", "later", "shorten", "lengthen",
    ] {
        assert!(
            tree.by_id(&format!("help.notes.{action}")).is_some(),
            "missing {action}"
        );
    }
    for row in &tree.nodes {
        if let Some(id) = row.id.as_deref()
            && id.starts_with("help.")
            && !id.starts_with("help.shortcuts.")
        {
            let [_, y, _, end] = row.bounds.unwrap();
            assert!(
                top <= y && y < end && end <= bottom,
                "{id} at {y}..{end} outside {top}..{bottom}"
            );
        }
    }
}

fn full_sheet(app: &App) -> Option<Tree> {
    let tree = app.tree();
    (tree
        .by_id("help.shortcuts.filter")?
        .value
        .as_deref()
        .unwrap_or("")
        .is_empty()
        && tree.by_id("help.edit.undo").is_some())
    .then_some(tree)
}

// Resizing can move both the scrollbar and Close after the list first appears.
fn settled_shortcut(app: &App, what: &str, find: impl Fn(&Tree) -> Option<&Node>) -> Node {
    let mut previous = None;
    app.until(what, 5.0, |app| {
        let prior = previous.take();
        let tree = full_sheet(app)?;
        let node = find(&tree)?;
        let rect @ [left, top, right, bottom] = node.bounds?;
        if node.disabled
            || right <= left
            || bottom <= top
            || !app.client_contains(rect, tree.pixels_per_point)
        {
            return None;
        }
        let geometry = (rect, tree.pixels_per_point);
        previous = Some((tree.frame, geometry));
        let (frame, last) = prior?;
        (frame < tree.frame && geometry == last).then(|| node.clone())
    })
}

fn scroll_shortcuts_at_minimum_size(app: &App) {
    app.resize(800, 500);
    app.hover(&app.by_id("help.shortcuts.filter"));
    let mut bar = settled_shortcut(app, "the shortcut scrollbar to settle", |tree| {
        let [left, _, right, top] = tree.by_id("help.shortcuts.filter")?.bounds?;
        let bottom = tree.by_id("help.shortcuts.close")?.bounds?[1];
        tree.nodes.iter().find(|n| {
            n.role == "ScrollBar"
                && n.bounds.is_some_and(|[x, y, edge, end]| {
                    left <= x && edge <= right && top <= y && end <= bottom
                })
        })
    });
    app.shot("keyboard-shortcuts-compact");
    // Aim inside the track, away from the boundary with the Close row.
    let [left, _, right, bottom] = bar.bounds.unwrap();
    bar.bounds = Some([left, bottom - (right - left), right, bottom]);
    app.hover(&bar);
    app.click(&bar);
    app.until("scrolling exposes the last View binding", 5.0, |app| {
        let tree = app.tree();
        let [_, top, _, end] = tree.by_id("help.view.search")?.bounds?;
        (tree.by_id("help.shortcuts.filter")?.bounds?[3] <= top
            && end <= tree.by_id("help.shortcuts.close")?.bounds?[1])
            .then_some(())
    });
    app.fullscreen();
}

#[test]
#[ignore = "opens and folds workspace panels on the private display"]
fn ci_editing_panels() {
    use serde_json::json;
    let app = App::start(Opts::default());
    let (screen_width, _) = app.fullscreen();
    let folded = app.by_id("browser.folded.instruments");
    let avatar = app.by_id("band.folded.Producer");
    let [left, _, right, _] = folded.bounds.unwrap();
    let [x, y, end_x, end_y] = avatar.bounds.unwrap();
    let width = f64::from(screen_width) / app.tree().pixels_per_point;
    assert!(
        (end_x - x - (end_y - y)).abs() <= 1.0 && end_x <= width - left + 1.0,
        "the whole round avatar must fit inside the Band rail: {x}..{end_x} in {width}"
    );
    assert!(((end_x - x) - (right - left)).abs() <= 1.0);
    assert!(app.by_id("layout.panel.detail").disabled);
    assert!(app.tree().by_id("panel.detail.resize").is_none());
    assert!(app.tree().by_id("panel.mixer.resize").is_none());
    app.shot("folded-workspace");
    app.hover(&avatar);
    app.by_id("band.producer.settings");
    assert_eq!(
        app.by_id("layout.panel.band").toggled,
        Some(false),
        "hover does not pin the Band"
    );
    app.hover(&folded);
    app.by_id("band.folded.Producer");
    app.click(&folded);
    app.by_id("browser.search");
    app.by_id("browser.group.instruments");
    app.click(&app.by_id("layout.panel.browser"));
    app.by_id("browser.folded.instruments");

    crate::producer::submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Bass"},{"cmd":"add_clip","track":0,"name":"Pulse"},
            {"cmd":"add_scene","name":"Verse"},{"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"add_bus","name":"Hall"}
        ]),
    );
    app.click(&app.by_id("scenes.cell.2.0.select"));
    app.by_id("panel.detail.resize");
    app.click(&app.by_id("layout.panel.detail"));
    app.until("manual close holds with the clip selected", 5.0, |a| {
        let t = a.tree();
        (t.by_id("scenes.cell.2.0.select")?.toggled == Some(true)
            && t.by_id("panel.detail.resize").is_none())
        .then_some(())
    });
    app.click(&app.by_id("track.0.select"));
    app.by_id("panel.detail.resize");
    app.mixer();
    assert!(app.tree().by_id("panel.detail.resize").is_none());
    let channel = app.by_id("mixer.track.0.gain");
    let master = app.by_id("mixer.master.gain");
    assert!(channel.center().unwrap().0 < master.center().unwrap().0);
    app.shot("scenes-mixer");
    app.click(&app.by_id("view.timeline"));
    app.by_id("panel.mixer.resize");
    app.click(&app.by_id("view.studio"));
    app.until("Studio keeps the central workspace", 5.0, |a| {
        let t = a.tree();
        (t.by_id("view.studio")?.toggled == Some(true) && t.by_id("panel.mixer.resize").is_none())
            .then_some(())
    });
    app.click(&app.by_id("view.timeline"));
    app.by_id("panel.mixer.resize");
    app.key("ctrl+alt+m");
    app.until("the mixer releases the bottom area", 5.0, |a| {
        a.tree().by_id("panel.mixer.resize").is_none().then_some(())
    });
    app.click(&app.by_id("track.0.select"));
    app.by_id("panel.detail.resize");
    crate::producer::submit(&app, json!([{"cmd":"remove_track","track":0}]));
    app.until("removing the selected track closes Detail", 5.0, |a| {
        let t = a.tree();
        (t.by_id("layout.panel.detail")?.disabled && t.by_id("panel.detail.resize").is_none())
            .then_some(())
    });
}
