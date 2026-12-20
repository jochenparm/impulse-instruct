use crate::{
    app::{App, Opts},
    window::command,
};
use serde_json::json;

#[test]
#[ignore = "pick and audition Timeline passes on a private display"]
fn ci_timeline_comp() {
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    app.click(&app.by_id("view.timeline"));
    let track = command(&app, json!({"cmd":"add_track","name":"Voice"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    command(
        &app,
        json!({"cmd":"set_track_color","track":track,"color":10}),
    );
    let bar = 3840;
    let takes = [60, 65, 68].map(|pitch| {
        let notes: Vec<_> = (0..32)
            .map(|i| {
                json!({
                    "pitch":pitch + [0,4,7,9,7,3,7,4][i%8],"start":i*480,"len":360
                })
            })
            .collect();
        json!({"notes":notes,"midi":[]})
    });
    let clip = command(
        &app,
        json!({"cmd":"record_takes","track":track,"name":"Hook","len":4*bar,"takes":takes}),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    command(
        &app,
        json!({"cmd":"place_clip","clip":clip,"start":bar,"len":4*bar}),
    );
    let base = format!("timeline.comp.{clip}");
    let lane = |take| format!("{base}.take.{take}");
    let click = |id: &str| app.click(&app.by_id(id));
    let project = || app.get("/api/project").1;
    let part = || project()["project"]["tracks"][0]["clips"][0].clone();
    let revision = || project()["project"]["rev"].as_u64().unwrap();
    let painted = || {
        let frame = app.tree().frame;
        app.until("render the changed take lanes", 5., |a| {
            (a.tree().frame > frame).then_some(())
        });
    };
    let wait = |what: &str, check: &dyn Fn() -> bool| {
        app.until(what, 10., |_| check().then_some(()));
        painted();
    };
    let drag = |take, from: f64, to: f64, held: &dyn Fn()| {
        let mut node = app.by_id(&lane(take));
        let [left, top, right, bottom] = node.bounds.unwrap();
        let x = left + from * (right - left);
        node.bounds = Some([x, top, x, bottom]);
        app.drag_then(&node, (to - from) * (right - left), 0., held);
    };
    app.by_id(&lane(1));
    painted();
    drag(2, 0.02, 0.49, &|| {});
    let first = json!([{"take":2,"from":0,"to":2*bar}]);
    wait("first two bars from pass 2", &|| {
        part()["comp"]["picks"] == first
    });
    drag(1, 0.98, 0.75, &|| {
        app.shot("comp-picking");
    });
    wait("last bar from pass 1", &|| {
        part()["comp"]["picks"][1] == json!({"take":1,"from":3*bar,"to":4*bar})
    });
    let assembled = part();
    for (i, pitch) in [(0, 65), (16, 68), (24, 60)] {
        assert_eq!(assembled["notes"][i]["pitch"], pitch);
    }
    app.shot("comp-lanes");
    app.key("ctrl+z");
    wait("one Undo removes one pick", &|| {
        part()["comp"]["picks"] == first
    });
    app.key("ctrl+shift+z");
    wait("Redo restores the chosen ranges", &|| part() == assembled);
    let at = revision();
    click(&format!("{}.solo", lane(1)));
    wait("only Take 1 is playing", &|| {
        project()["performance"]["audition"]["take"] == 1
    });
    click(&format!("{}.solo", lane(2)));
    wait("audition switched to Take 2", &|| {
        project()["performance"]["audition"]["take"] == 2
    });
    click(&format!("{}.solo", lane(2)));
    wait("audition ended", &|| {
        project()["performance"]["playing"] == false
    });
    assert_eq!(revision(), at);
    click(&format!("{}.delete", lane(1)));
    wait("newest fills the deleted take's range", &|| {
        part()["comp"]["takes"].as_array().unwrap().len() == 2 && part()["comp"]["picks"] == first
    });
    app.key("ctrl+z");
    wait("Undo restores the deleted take", &|| part() == assembled);
    drag(1, 0.1, 0.5, &|| {
        command(&app, json!({"cmd":"delete_take","clip":clip,"take":2}));
        painted();
    });
    assert!(
        part()["comp"]["picks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["from"] == 3 * bar)
    );
    app.key("ctrl+z");
    wait("the interrupted gesture left no edit", &|| {
        part() == assembled
    });
    // Same visible span and placement, different bar line under the pointer.
    drag(1, 0.02, 0.25, &|| {
        command(
            &app,
            json!({"cmds":[
                {"cmd":"set_meter_change","bar":2,"num":3,"den":4},
                {"cmd":"set_meter_change","bar":3,"num":5,"den":4},
                {"cmd":"set_meter_change","bar":4,"num":4,"den":4}
            ]}),
        );
        painted();
    });
    assert_eq!(part()["comp"]["picks"], assembled["comp"]["picks"]);
    app.key("ctrl+z");
    wait("one Undo removes the meter changes", &|| {
        project()["project"]["meter_changes"]
            .as_array()
            .is_none_or(Vec::is_empty)
    });
    assert_eq!(part(), assembled);
    app.resize(800, 500);
    app.by_id(&format!("{base}.flatten"));
    app.shot("comp-minimum");
    click(&format!("{base}.flatten"));
    wait("flatten removes takes", &|| part()["comp"].is_null());
    assert_eq!(part()["notes"], assembled["notes"]);
    assert!(app.tree().by_id(&lane(3)).is_none());
    app.key("ctrl+z");
    wait("Undo restores the comp", &|| part() == assembled);
    let top = app.by_id(&format!("timeline.track.{track}.lane"));
    let visible = || {
        let tree = app.tree();
        (1..=3).all(|id| {
            tree.by_id(&lane(id))
                .and_then(|n| n.bounds)
                .is_some_and(|b| b[1] >= 205. && b[3] < 490.)
        })
    };
    for _ in 0..10 {
        if visible() {
            break;
        }
        app.scroll_down(&top);
    }
    wait("all the passes at minimum height", &visible);
    app.shot("comp-minimum-lanes");
}

#[test]
#[ignore = "Timeline controls and Browser drops in a real window"]
fn ci_timeline_track_handles() {
    use crate::{
        app::SINE,
        producer::{project, submit},
    };
    let app = App::start(Opts::default());
    let click = |id: &str| app.click(&app.by_id(id));
    let add = |name| submit(&app, json!([{"cmd":"add_track","name":name}]));
    add("Bass");
    click("view.timeline");
    app.by_id("timeline.append");
    app.expand_rail("browser");
    let drop = |id: &str, held: &dyn Fn()| {
        let row = app.by_id(&format!("browser.instruments.{SINE}"));
        let (x, y) = row.center().unwrap();
        let (tx, ty) = app.by_id(id).center().unwrap();
        app.drag_then(&row, tx - x, ty - y, held);
    };
    drop("track.0.select", &|| {
        assert_eq!(app.post("/api/undo", json!({})).0, 200);
        add("Reed");
        app.until("the track number is reused during the drag", 5., |a| {
            (a.tree().by_id("track.0.select")?.name()? == "Reed").then_some(())
        });
    });
    app.by_id("timeline.track.drop.error");
    let before = project(&app);
    assert!(before["tracks"][0]["instrument"].is_null());
    drop("timeline.append", &|| {});
    app.until("the new track opens with its instrument", 5., |a| {
        (project(a)["tracks"][1]["instrument"]["plugin"] == SINE
            && a.tree().by_id("track.1.select")?.toggled == Some(true))
        .then_some(())
    });
    app.by_id("device.1.card");
    app.key("ctrl+z");
    app.until("one Undo removes both track and plugin", 5., |a| {
        (project(a) == before && a.tree().by_id("track.1.select").is_none()).then_some(())
    });
    click("layout.panel.browser");
    app.until("the library folds", 5., |a| {
        a.tree()
            .by_id("panel.browser.resize")
            .is_none()
            .then_some(())
    });
    if app.tree().by_id("panel.detail.resize").is_some() {
        click("layout.panel.detail");
    }
    for field in ["mute", "solo", "arm", "lock"] {
        let id = format!("timeline.track.0.{field}");
        click(&id);
        app.until(&format!("the track applies {field}"), 5., |a| {
            let p = a.get("/api/project").1;
            let applied = match field {
                "arm" => p["performance"]["arming"]["tracks"] == serde_json::json!([0]),
                "lock" => p["project"]["locks"] == json!([{"kind":"track","id":0}]),
                _ => p["project"]["tracks"][0]["mix"][field] == true,
            };
            (applied && a.tree().by_id(&id)?.toggled == Some(true)).then_some(())
        });
    }
    app.shot("timeline-track-controls");
    app.resize(800, 500);
    let button = app.by_id("timeline.track.0.lock");
    assert!(button.bounds.unwrap()[2] <= app.by_id("timeline.track.0.lane").bounds.unwrap()[0]);
    app.shot("timeline-track-minimum");
    app.click(&button);
    app.until("the minimum window can unlock the track", 5., |a| {
        (a.tree().by_id("timeline.track.0.lock")?.toggled == Some(false)).then_some(())
    });
}

#[test]
#[ignore = "edits the Timeline tempo and meter maps in the real window"]
fn ci_next_timeline_tempo_and_meter() {
    let app = App::start(Opts::default());
    let click = |id: &str| app.click(&app.by_id(id));
    let arrange = |submenu: &str| {
        app.until("the previous Arrange menu has closed", 5., |a| {
            let tree = a.tree();
            (tree.by_id("timeline.meter").is_none() && tree.by_id("timeline.tempo").is_none())
                .then_some(())
        });
        click("timeline.arrange");
        click(submenu);
    };
    let field = |id: &str, value: &str| {
        click(id);
        app.key("ctrl+a");
        app.type_text(value);
        app.key("Return");
    };
    let denominator = |id: &str| {
        if app.tree().by_id(id).is_none() {
            click("timeline.meter.den");
        }
        click(id);
    };
    let expect_map = |name: &str, expected: serde_json::Value| {
        app.until(&format!("{name} = {expected}"), 5.0, |app| {
            (app.get("/api/project").1["project"][name] == expected).then_some(())
        });
    };

    click("view.timeline");
    arrange("timeline.meter");
    field("timeline.meter.num", "7");
    denominator("timeline.meter.den.8");
    click("timeline.meter.set");
    let first = json!({"bar":2,"num":7,"den":8});
    expect_map("meter_changes", json!([first]));
    assert_eq!(app.by_id("timeline.meter.marker.2").name(), Some("7/8"));

    arrange("timeline.meter");
    field("timeline.meter.bar", "3");
    field("timeline.meter.num", "5");
    denominator("timeline.meter.den.4");
    click("timeline.meter.set");
    let both = json!([first, {"bar":3,"num":5,"den":4}]);
    expect_map("meter_changes", both.clone());
    assert_eq!(app.by_id("timeline.meter.marker.3").name(), Some("5/4"));

    // At 960 PPQ, one 4/4 bar and one 7/8 bar put bar 3 at 7200.
    arrange("timeline.tempo");
    field("timeline.tempo.bar", "3");
    field("timeline.tempo.bpm", "96.125");
    click("timeline.tempo.ramp");
    click("timeline.tempo.set");
    let ramp = json!([{"tick":7200,"bpm":96.125,"ramp":true}]);
    expect_map("tempo_changes", ramp.clone());
    let meter = app.by_id("timeline.meter.marker.3");
    let tempo = app.by_id("timeline.tempo.marker.7200");
    assert_eq!(meter.name(), Some("5/4"));
    assert_eq!(tempo.name(), Some("96.1 BPM"));
    assert!((meter.bounds.unwrap()[0] - tempo.bounds.unwrap()[0]).abs() < 1.0);
    app.shot("timeline-ramp-and-meters");

    click("timeline.tempo.marker.7200");
    assert_eq!(app.by_id("timeline.tempo.ramp").toggled, Some(true));
    // Focusing the field without typing must not round the saved point to its lane caption.
    click("timeline.tempo.bpm");
    click("timeline.tempo.ramp");
    click("timeline.tempo.set");
    expect_map("tempo_changes", json!([{"tick":7200,"bpm":96.125}]));
    app.key("ctrl+z");
    expect_map("tempo_changes", ramp);

    arrange("timeline.meter");
    click("timeline.meter.remove.3");
    expect_map("meter_changes", json!([first]));
    app.until("the second meter marker disappears", 5.0, |app| {
        app.tree()
            .by_id("timeline.meter.marker.3")
            .is_none()
            .then_some(())
    });
    app.key("ctrl+z");
    expect_map("meter_changes", both);
    assert_eq!(app.by_id("timeline.meter.marker.3").name(), Some("5/4"));
    app.resize(900, 650);
    click("layout.panel.detail");
    let ruler = app.by_id("timeline.ruler");
    let bar = "timeline.meter.marker.2";
    let [start, _, end, _] = app.by_id(bar).bounds.unwrap();
    app.scroll_down(&ruler);
    app.scroll_down(&ruler);
    let mut previous = None;
    let point = app.until("the ramp and meter align after zooming out", 5.0, |app| {
        let tree = app.tree();
        let [left, _, right, _] = tree.by_id(bar)?.bounds?;
        let point = tree.by_id("timeline.tempo.marker.7200")?;
        let x = point.bounds?[0];
        let last = previous.replace((tree.frame, x))?;
        (right - left < end - start
            && (x - right).abs() < 1.0
            && last.0 < tree.frame
            && last.1 == x)
            .then(|| point.clone())
    });
    app.shot("timeline-ramp-and-meters-narrow");
    app.click(&point);
    assert_eq!(app.by_id("timeline.tempo.ramp").toggled, Some(true));
}

fn part(app: &App, track: u64, color: u8, clip: &str, pitches: &[u8]) -> (u64, u64) {
    command(
        app,
        json!({"cmd":"set_track_color","track":track,"color":color}),
    );
    let notes: Vec<_> = pitches
        .iter()
        .enumerate()
        .map(|(i, pitch)| json!({"start":i*480,"len":360,"pitch":pitch,"vel":96}))
        .collect();
    let clip = command(
        app,
        json!({"cmd":"add_clip","track":track,"name":clip,"bars":1,"notes":notes}),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    (track, clip)
}

#[test]
#[ignore = "drives timeline placement, loop and zoom on the private display"]
fn ci_next_timeline_drag() {
    let app = App::start(Opts::default());
    let bar = 3840;
    app.click(&app.by_id("view.timeline"));
    // Wait for the Timeline panel to take over from Scenes.
    let add_track = app.until("the Timeline add-track button", 5.0, |app| {
        let tree = app.tree();
        let button = tree.by_id("track.add")?;
        (tree.by_id("view.timeline")?.toggled == Some(true)
            && button.name() == Some("Add track")
            && button.bounds.is_some())
        .then(|| button.clone())
    });
    let append = app.by_id("timeline.append");
    assert!(add_track.center().unwrap().0 < append.bounds.unwrap()[0]);
    app.double_click(&append);
    let bass = app.until(
        "the timeline creates Track 1 in an empty project",
        10.0,
        |app| {
            let project = app.get("/api/project").1;
            let track = &project["project"]["tracks"][0];
            (track["name"] == "Track 1")
                .then(|| track["id"].as_u64())
                .flatten()
        },
    );
    command(
        &app,
        json!({"cmd":"rename_track","track":bass,"name":"Bass"}),
    );
    let keys = command(&app, json!({"cmd":"add_track","name":"Keys"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let (t, c) = part(&app, bass, 7, "Pulse", &[36, 43, 38, 46, 41, 43, 38, 36]);
    let (keys, chord) = part(&app, keys, 2, "Arpeggio", &[60, 64, 67, 72, 67, 64, 62, 69]);
    command(&app, json!({"cmd":"set_owner","track":t,"owner":"Bassist"}));
    for selected in [keys, t] {
        app.click(&app.by_id(&format!("track.{selected}.select")));
        app.until(
            "both track headers to report the new selection and their captions",
            5.0,
            |a| {
                let tree = a.tree();
                for (id, name, caption) in [(t, "Bass", "Bassist"), (keys, "Keys", "1 clip")] {
                    let button = tree.by_id(&format!("track.{id}.select"))?;
                    (button.label.as_deref() == Some(name)
                        && button.value.as_deref() == Some(caption)
                        && button.toggled == Some(id == selected))
                    .then_some(())?;
                }
                Some(())
            },
        );
    }
    let sections = [("Build", 4), ("Drop", 3)].map(|(name, bars)| {
        let scene = command(&app, json!({"cmd":"add_scene","name":name}))["created"][0]["scene"]
            .as_u64()
            .unwrap();
        for (track, clip) in [(keys, chord), (t, c)] {
            command(
                &app,
                json!({"cmd":"set_scene_clip","scene":scene,"track":track,"clip":clip}),
            );
        }
        json!({"scene":scene,"bars":bars})
    });
    command(
        &app,
        json!({"cmd":"set_song","slots":sections,"looped":false}),
    );
    command(
        &app,
        json!({"cmd":"set_tempo_change","tick":bar*4,"bpm":112.0}),
    );
    command(
        &app,
        json!({"cmd":"place_clip","clip":c,"start":0,"len":bar*2}),
    );
    command(
        &app,
        json!({"cmd":"place_clip","clip":chord,"start":0,"len":bar*4}),
    );
    command(
        &app,
        json!({"cmd":"place_clip","clip":chord,"start":bar*5,"len":bar*2}),
    );
    let keys_before = app.get("/api/project").1["project"]["tracks"][1].clone();
    assert_eq!(
        app.by_id("timeline.section.slot.0").label.as_deref(),
        Some("Build")
    );
    assert_eq!(
        app.by_id(&format!("timeline.tempo.marker.{}", bar * 4))
            .label
            .as_deref(),
        Some("112.0 BPM")
    );
    app.click(&app.by_id("layout.panel.detail"));
    app.until("Detail folded", 5.0, |app| {
        (app.tree().by_id("layout.panel.detail")?.toggled == Some(false)).then_some(())
    });
    let lane = app.by_id(&format!("timeline.track.{t}.lane"));
    let [left, _, right, _] = lane.bounds.unwrap();
    let bar_width = (right - left) / 8.0;
    app.drag(
        &app.by_id(&format!("timeline.placement.{t}.0")),
        bar_width,
        0.0,
    );
    let extent = |start, len| {
        app.until(
            "one placement at the edited start and length",
            10.0,
            |app| {
                let project = app.get("/api/project").1;
                let placements = &project["project"]["tracks"][0]["timeline"];
                (placements == &json!([{"clip":c,"start":start,"len":len}])).then_some(())
            },
        );
    };
    extent(bar, bar * 2);
    app.until("drag selects the clip and opens its detail", 5.0, |app| {
        (app.tree().by_id("layout.panel.detail")?.toggled == Some(true)).then_some(())
    });
    app.drag(
        &app.by_id(&format!("timeline.placement.{t}.{bar}.resize")),
        bar_width,
        0.0,
    );
    extent(bar, bar * 3);
    app.key("ctrl+z");
    extent(bar, bar * 2);
    app.key("ctrl+shift+z");
    extent(bar, bar * 3);
    app.drag(&app.by_id("timeline.loop.brace"), -bar_width * 2.0, 0.0);
    app.until("loop spans bars three and four", 10.0, |app| {
        (app.get("/api/project").1["project"]["loop_region"] == json!({"start":bar*2, "end":bar*4}))
            .then_some(())
    });
    app.drag(&app.by_id("timeline.loop.brace.end"), bar_width, 0.0);
    app.until("the right loop handle changes just the end", 5.0, |app| {
        (app.get("/api/project").1["project"]["loop_region"] == json!({"start":bar*2, "end":bar*5}))
            .then_some(())
    });
    app.key("ctrl+z");
    app.until("one undo restores the entire brace gesture", 5.0, |app| {
        (app.get("/api/project").1["project"]["loop_region"] == json!({"start":bar*2, "end":bar*4}))
            .then_some(())
    });
    let id = format!("timeline.placement.{t}.{bar}");
    let width = |b: [f64; 4]| b[2] - b[0];
    let before = width(app.by_id(&id).bounds.unwrap());
    let last_chord = format!("timeline.placement.{keys}.{}", bar * 5);
    let far_grip = format!("{last_chord}.resize");
    app.by_id(&far_grip);
    let mut at_start = app.by_id("timeline.ruler");
    let [x, y, _, bottom] = at_start.bounds.unwrap();
    at_start.bounds = Some([x + 1.0, y, x + 1.0, bottom]);
    app.scroll_up(&at_start);
    app.until(
        "the placement expands as the timeline zooms in",
        10.0,
        |app| {
            let tree = app.tree();
            let b = tree.by_id(&id)?.bounds?;
            (width(b) > before * 1.1
                && tree.by_id(&last_chord).is_some()
                && tree.by_id(&far_grip).is_none())
            .then_some(())
        },
    );
    let zoomed = app.tree();
    assert!(
        zoomed.by_id(&last_chord).is_some(),
        "the start of the last chord is visible"
    );
    assert!(
        zoomed.by_id(&far_grip).is_none(),
        "a clipped block has no resize grip at the viewport edge"
    );
    assert_eq!(
        app.get("/api/project").1["project"]["tracks"][1],
        keys_before
    );
    app.shot("timeline-placements-loop");
    queued_placement(&app, t, c, bar);
    ruler_and_locator(&app, u64::from(bar));
}

fn ruler_and_locator(app: &App, bar: u64) {
    app.fullscreen();
    app.right_click(&app.by_id("timeline.ruler"));
    app.click(&app.by_id("timeline.marker.add"));
    let (marker, tick) = app.until("one locator under the middle of the ruler", 5.0, |app| {
        let project = app.get("/api/project").1;
        let markers = project["project"]["markers"].as_array()?;
        let [m] = markers.as_slice() else { return None };
        Some((m["id"].as_u64()?, m["tick"].as_u64()?))
    });
    let id = format!("timeline.marker.{marker}");
    app.right_click(&app.by_id(&id));
    app.click(&app.by_id("timeline.marker.name"));
    app.key("ctrl+a");
    app.type_text("Verse");
    app.click(&app.by_id("timeline.marker.rename"));
    app.until("the same flag shows its new name", 5.0, |app| {
        (app.tree().by_id(&id)?.name() == Some("Verse")).then_some(())
    });
    let measure = || app.by_id(&id).bounds.unwrap()[0];
    let x = measure();
    let [left, _, right, _] = app.by_id("timeline.ruler").bounds.unwrap();
    let bar_width = (x - left) * bar as f64 / tick as f64;
    assert!(bar_width > 0.0);
    app.drag(&app.by_id(&id), bar_width, 0.0);
    app.until("the locator moves by one bar", 5.0, |app| {
        (app.get("/api/project").1["project"]["markers"][0]["tick"] == tick + bar).then_some(())
    });
    app.key("ctrl+z");
    app.until("one undo restores the locator", 5.0, |app| {
        (app.get("/api/project").1["project"]["markers"][0]["tick"] == tick).then_some(())
    });
    // Position the wheel over the flag's tick. A second flag a bar away measures scale.
    let mut at = app.by_id("timeline.ruler");
    let [_, y, _, bottom] = at.bounds.unwrap();
    let next_bar = x + bar_width + 2.0;
    at.bounds = Some([next_bar, y, next_bar, bottom]);
    app.click(&at);
    app.key("shift+l");
    let other = app.until(
        "shortcut sets another locator at the next bar",
        5.0,
        |app| {
            let project = app.get("/api/project").1;
            let markers = project["project"]["markers"].as_array()?;
            let m = markers.iter().find(|m| m["tick"] == tick + bar)?;
            m["id"].as_u64()
        },
    );
    let next = format!("timeline.marker.{other}");
    app.right_click(&app.by_id(&next));
    app.click(&app.by_id("timeline.marker.name"));
    app.key("ctrl+a");
    app.type_text("Drop");
    app.click(&app.by_id("timeline.marker.rename"));
    at.bounds = Some([x, y, x, bottom]);
    let prev_span = app.by_id(&next).bounds.unwrap()[0] - x;
    app.scroll_up(&at);
    app.until(
        "wheel zoom keeps its tick and separates its neighbour",
        5.0,
        |app| {
            let tree = app.tree();
            let now = tree.by_id(&id)?.bounds?[0];
            let span = tree.by_id(&next)?.bounds?[0] - now;
            ((now - x).abs() < 2.0 && span > prev_span + 3.0).then_some(())
        },
    );
    let distance = (right - left) / 8.0;
    app.drag(&app.by_id("timeline.ruler"), -distance, 0.0);
    app.until(
        "dragging the ruler scrolls the grid and its locators",
        5.0,
        |app| (app.tree().by_id(&id)?.bounds?[0] < x - distance * 0.75).then_some(()),
    );
    assert_eq!(
        app.get("/api/project").1["project"]["markers"][0]["tick"],
        tick
    );
    command(
        app,
        json!({"cmd":"set_loop_region","region":{"start":tick,"end":tick+bar}}),
    );
    app.until(
        "both flags and the brace align in the same bar ruler",
        5.0,
        |app| {
            let tree = app.tree();
            let [_, top, _, bottom] = tree.by_id("timeline.ruler")?.bounds?;
            let [start, flag_y, _, flag_end] = tree.by_id(&id)?.bounds?;
            let end = tree.by_id(&next)?.bounds?[0];
            let [left, brace_y, right, brace_end] = tree.by_id("timeline.loop.region")?.bounds?;
            (top <= flag_y
                && flag_end <= bottom
                && top <= brace_y
                && brace_end <= bottom
                && (left - start).abs() < 1.0
                && (right - end).abs() < 1.0)
                .then_some(())
        },
    );
    app.shot("timeline-ruler-locators");
    app.right_click(&app.by_id(&id));
    app.click(&app.by_id("timeline.marker.remove"));
    app.until("removing Verse leaves Drop in place", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(&id).is_none() && tree.by_id(&next)?.name() == Some("Drop")).then_some(())
    });
    app.key("ctrl+z");
    app.until("undo restores the renamed locator", 5.0, |app| {
        (app.tree().by_id(&id)?.name() == Some("Verse")).then_some(())
    });
    let tick = tick + bar / 2;
    let add_cue = || {
        command(
            app,
            json!({"label":"New cue","cmds":[{"cmd":"add_marker","name":"Cue","tick":tick}]}),
        )
    };
    let cue = add_cue()["created"][0]["marker"].as_u64().unwrap();
    let cue_id = format!("timeline.marker.{cue}");
    let replace_cue = || {
        assert_eq!(app.post("/api/undo", json!(null)).0, 200);
        assert_eq!(add_cue()["created"][0]["marker"], cue);
    };
    app.right_click(&app.by_id(&cue_id));
    app.by_id("timeline.marker.remove");
    replace_cue();
    app.until("retiring the locator closes its old menu", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(&cue_id)?.name() == Some("Cue")
            && tree.by_id("timeline.marker.remove").is_none())
        .then_some(())
    });
    let before = app.get("/api/project").1["project"]["rev"]
        .as_u64()
        .unwrap();
    app.drag_with(&app.by_id(&cue_id), distance, 0.0, replace_cue, || {});
    let after = app.get("/api/project").1;
    assert_eq!(
        after["project"]["rev"],
        before + 2,
        "only Undo and the replacement earn revisions"
    );
    assert_eq!(after["undo"], "New cue");
    let held = after["project"]["markers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == cue)
        .unwrap();
    assert_eq!(held["tick"], tick);
}

#[test]
#[ignore = "refuses an overlapping drag and removes the placement that was pressed"]
fn ci_next_timeline_refused_move_keeps_selection() {
    let app = App::start(Opts::default());
    let bar = 3840;
    let track = command(&app, json!({"cmd":"add_track","name":"Bass"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let clip = command(
        &app,
        json!({"cmd":"add_clip","track":track,"name":"Pulse","bars":1}),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    for start in [0, bar] {
        command(
            &app,
            json!({"cmd":"place_clip","clip":clip,"start":start,"len":bar}),
        );
    }
    app.click(&app.by_id("view.timeline"));
    let source = app.by_id(&format!("timeline.placement.{track}.0"));
    let destination = app.by_id(&format!("timeline.placement.{track}.{bar}"));
    let project = app.get("/api/project").1;
    let log = app.get("/api/log").1;
    app.drag(
        &source,
        destination.center().unwrap().0 - source.center().unwrap().0,
        0.0,
    );
    app.until("the conductor's overlap refusal", 5.0, |app| {
        app.tree()
            .nodes
            .iter()
            .any(|n| {
                n.name()
                    .is_some_and(|s| s.contains("placements on a track cannot overlap"))
            })
            .then_some(())
    });
    assert_eq!(app.get("/api/project").1, project);
    assert_eq!(app.get("/api/log").1, log);
    let placements = |start| {
        // The API can report a move before the window has adopted the new selection.
        let selected = format!("timeline.placement.{track}.{start}");
        let menu = app.until(&format!("Arrange with {selected} selected"), 5., |app| {
            let tree = app.tree();
            (tree.by_id(&selected)?.toggled == Some(true)
                && tree.by_id("timeline.placement").is_none())
            .then_some(())?;
            tree.by_id("timeline.arrange").cloned()
        });
        app.click(&menu);
        let item = app.until(&format!("Placements for {selected}"), 10., |app| {
            app.tree()
                .by_id("timeline.placement")
                .filter(|n| n.bounds.is_some())
                .cloned()
        });
        app.click(&item);
    };
    placements(0);
    assert_eq!(
        app.by_id("timeline.placement.start").value.as_deref(),
        Some("0")
    );
    assert_eq!(
        app.by_id("timeline.placement.length").value.as_deref(),
        Some("3840")
    );
    app.click(&app.by_id("timeline.placement.remove"));
    app.until("Remove leaves only the stationary instance", 5.0, |app| {
        let project = app.get("/api/project").1;
        (project["project"]["tracks"][0]["timeline"]
            == json!([{"clip":clip,"start":bar,"len":bar}])
            && project["undo"] == "Remove placement")
            .then_some(())
    });

    let remaining_id = format!("timeline.placement.{track}.{bar}");
    let removed_id = format!("timeline.placement.{track}.0");
    let remaining = app.until(
        "the surviving block on the unobstructed Timeline",
        5.0,
        |app| {
            let tree = app.tree();
            if tree.by_id(&removed_id).is_some() || tree.by_id("timeline.placement").is_some() {
                return None;
            }
            tree.by_id(&remaining_id).cloned()
        },
    );
    app.click(&remaining);
    placements(bar);
    let start = 5760;
    app.click(&app.by_id("timeline.placement.start"));
    app.key("ctrl+a");
    app.type_text("5760");
    app.key("Return");
    assert_eq!(
        app.by_id("timeline.placement.start").value.as_deref(),
        Some("5760")
    );
    app.click(&app.by_id("timeline.placement.edit"));
    app.until(
        "the placement moves to the start entered in Arrange",
        5.0,
        |app| {
            (app.get("/api/project").1["project"]["tracks"][0]["timeline"]
                == json!([{"clip":clip,"start":start,"len":bar}]))
            .then_some(())
        },
    );
    placements(start);
    app.click(&app.by_id("timeline.placement.remove"));
    app.until(
        "the moved placement remains selected for Remove",
        5.0,
        |app| {
            (app.get("/api/project").1["project"]["tracks"][0]["timeline"] == json!([]))
                .then_some(())
        },
    );
}

#[test]
#[ignore = "opens a saved loop and edits its numeric range in Arrange"]
fn ci_next_timeline_saved_loop_draft() {
    let app = App::start(Opts::default());
    let saved = json!({"start":7680,"end":15360});
    let region = || app.get("/api/project").1["project"]["loop_region"].clone();
    command(&app, json!({"cmd":"set_loop_region","region":saved}));
    app.click(&app.by_id("view.timeline"));
    let open = || {
        app.click(&app.by_id("timeline.arrange"));
        app.click(&app.by_id("timeline.loop"));
    };
    let unchanged = app.get("/api/project").1;
    open();
    assert_eq!(
        app.by_id("timeline.loop.start").value.as_deref(),
        Some("7680")
    );
    assert_eq!(
        app.by_id("timeline.loop.end").value.as_deref(),
        Some("15360")
    );
    app.click(&app.by_id("timeline.loop.set"));
    app.until("the loop menu to close", 5.0, |app| {
        app.tree()
            .by_id("timeline.loop.set")
            .is_none()
            .then_some(())
    });
    assert_eq!(app.get("/api/project").1, unchanged);

    command(
        &app,
        json!({"cmd":"set_loop_region","region":{"start":3840,"end":11520}}),
    );
    open();
    let start = app.by_id("timeline.loop.start");
    assert_eq!(start.value.as_deref(), Some("3840"));
    assert_eq!(
        app.by_id("timeline.loop.end").value.as_deref(),
        Some("11520")
    );
    let saved_x = app.by_id("timeline.loop.brace.start").center().unwrap().0;
    app.drag(&start, 25.0, 0.0);
    let from = app.until("the edited loop start", 5.0, |app| {
        app.tree()
            .by_id("timeline.loop.start")?
            .value
            .as_ref()?
            .parse::<u32>()
            .ok()
            .filter(|v| *v > 3840 && *v < 11520)
    });
    assert_eq!(region(), json!({"start":3840,"end":11520}));
    app.click(&app.by_id("timeline.loop.set"));
    app.until("the edited draft to become the saved loop", 5.0, |_| {
        (region() == json!({"start":from,"end":11520})).then_some(())
    });

    app.until("the loop brace to move and the menu to close", 5., |a| {
        let tree = a.tree();
        let x = tree.by_id("timeline.loop.brace.start")?.center()?.0;
        (x > saved_x && tree.by_id("timeline.loop").is_none()).then_some(())
    });
    open();
    app.drag(&app.by_id("timeline.loop.end"), -25.0, 0.0);
    let to = app.until("the end field to show the draft", 5.0, |app| {
        let value = app.tree().by_id("timeline.loop.end")?.value.clone()?;
        (value.parse::<u32>().ok()? < 11520).then_some(value)
    });
    command(&app, json!({"cmd":"set_loop_region","region":saved}));
    assert_eq!(app.by_id("timeline.loop.end").value.as_ref(), Some(&to));
    app.click(&app.by_id("timeline.loop.set"));
    app.until("a conflicting loop change to be reported", 5.0, |app| {
        app.tree()
            .nodes
            .iter()
            .any(|n| {
                n.name()
                    .is_some_and(|s| s.contains("Loop changed while the menu was open"))
            })
            .then_some(())
    });
    assert_eq!(region(), saved);
}

#[test]
#[ignore = "holds a Timeline placement while a second writer replaces it"]
fn ci_next_timeline_replaced_placement_ignores_held_drag() {
    let app = App::start(Opts::default());
    app.click(&app.by_id("view.timeline"));
    let track = command(&app, json!({"cmd":"add_track","name":"Placed"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let [a, b] = ["Original A", "Replacement B"].map(|name| {
        command(
            &app,
            json!({"cmd":"add_clip","track":track,"name":name,"bars":2}),
        )["created"][0]["clip"]
            .as_u64()
            .unwrap()
    });
    let bar = 3840;
    let len = 2 * bar;
    command(
        &app,
        json!({"cmd":"place_clip","clip":a,"start":0,"len":len,"offset":bar}),
    );
    for (suffix, pressed, replacement, name) in [
        ("", "Original A", b, "Replacement B"),
        (".resize", "Replacement B", a, "Original A"),
    ] {
        let project = drag_across_replacement(&app, track, suffix, pressed, name, || {
            command(
                &app,
                json!({"cmds":[
                    {"cmd":"remove_placement","track":track,"start":0},
                    {"cmd":"place_clip","clip":replacement,"start":0,"len":len,"offset":bar}
                ]}),
            )
        });
        assert_eq!(
            project["project"]["tracks"][0]["timeline"],
            json!([{"clip":replacement,"start":0,"len":len,"offset":bar}])
        );
    }
}

#[test]
#[ignore = "holds a Timeline placement across Undo and reuse of its clip ID"]
fn ci_next_timeline_reused_clip_ignores_held_drag() {
    let app = App::start(Opts::default());
    app.click(&app.by_id("view.timeline"));
    let track = command(&app, json!({"cmd":"add_track","name":"Placed"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let clip = app.get("/api/project").1["project"]["next_id"]
        .as_u64()
        .unwrap();
    let bar = 3840;
    let len = 2 * bar;
    let add_and_place = |name| {
        let receipt = command(
            &app,
            json!({"label":name,"cmds":[
                {"cmd":"add_clip","track":track,"name":name,"bars":2},
                {"cmd":"place_clip","clip":clip,"start":0,"len":len,"offset":bar}
            ]}),
        );
        assert_eq!(receipt["created"][0]["clip"], clip);
        receipt
    };
    let undo = || assert_eq!(app.post("/api/undo", json!(null)).0, 200);
    for suffix in ["", ".resize"] {
        add_and_place("Original A");
        let project =
            drag_across_replacement(&app, track, suffix, "Original A", "Replacement B", || {
                undo();
                add_and_place("Replacement B")
            });
        assert_eq!(
            project["project"]["tracks"][0]["timeline"],
            json!([{"clip":clip,"start":0,"len":len,"offset":bar}])
        );
        assert_eq!(project["undo"], "Replacement B");
        undo();
        let undone = app.get("/api/project").1;
        assert_eq!(undone["redo"], "Replacement B");
        assert_eq!(undone["project"]["tracks"][0]["clips"], json!([]));
        assert_eq!(undone["project"]["tracks"][0]["timeline"], json!([]));
    }
}

// Replace the clip between pointer-down and the first motion, waiting until
// the replacement has been drawn. Releasing must not add another history step.
fn drag_across_replacement(
    app: &App,
    track: u64,
    suffix: &str,
    pressed: &str,
    replacement: &str,
    replace: impl FnOnce() -> serde_json::Value,
) -> serde_json::Value {
    let placement = format!("timeline.placement.{track}.0");
    let control = app.until("the placement to press", 5.0, |app| {
        let tree = app.tree();
        if tree.by_id(&placement)?.name()? != pressed {
            return None;
        }
        tree.by_id(&format!("{placement}{suffix}")).cloned()
    });
    let lane = app.by_id(&format!("timeline.track.{track}.lane"));
    let [left, _, right, _] = lane.bounds.unwrap();
    let bar_width = (right - left) / 8.0;
    let mut replaced_at = None;
    app.drag_with(
        &control,
        bar_width,
        0.0,
        || {
            replaced_at = replace()["rev"].as_u64();
            app.until(
                "the replacement to appear under the held pointer",
                5.0,
                |app| (app.tree().by_id(&placement)?.name()? == replacement).then_some(()),
            );
        },
        || {},
    );
    let project = app.get("/api/project").1;
    assert_eq!(
        project["project"]["rev"],
        replaced_at.expect("replacement revision"),
        "the gesture on {pressed} edited {replacement}"
    );
    project
}

fn queued_placement(app: &App, track: u64, clip: u64, bar: u32) {
    command(app, json!({"cmd":"set_loop_region","region":null}));
    app.click(&app.by_id("layout.panel.detail"));
    let playing_bar = play_from_first_beat(app);

    let start = 5 * bar;
    let live = format!("timeline.placement.{track}.{start}");
    let preview = format!("timeline.preview.{track}.{start}");
    let landing = format!("API · bar {} · in ", playing_bar + 1);
    let http = app.http.clone();
    let url = app.url("/api/cmd");
    std::thread::scope(|scope| {
        // This request returns when the conductor prepares the new project for the audio clock.
        let request = scope.spawn(move || {
            let tx = json!({"at":"next_bar","cmds":[{"cmd":"place_clip","clip":clip,"start":start,"len":bar}]});
            let reply = http.post(url).send_json(tx).expect("queue placement");
            assert_eq!(reply.status(), 200);
        });
        app.until("queued Pulse, its author and its landing bar", 8.0, |app| {
            let tree = app.tree();
            tree.by_id("timeline.upcoming")?
                .name()?
                .strip_prefix(&landing)?;
            assert_eq!(tree.by_id(&preview)?.name(), Some("Queued Pulse"));
            assert!(
                tree.by_id(&live).is_none(),
                "queued placement is already editable"
            );
            Some(())
        });
        app.shot("timeline-queued-placement");
        app.until(
            "Pulse becomes editable when the clock reaches the landing bar",
            8.0,
            |app| {
                let tree = app.tree();
                if tree.by_id("timeline.upcoming").is_some() {
                    assert!(
                        tree.by_id(&live).is_none(),
                        "placement appeared before the bar"
                    );
                    assert!(
                        tree.by_id(&preview).is_some(),
                        "preview vanished before the bar"
                    );
                    return None;
                }
                (tree.by_id(&live)?.name() == Some("Pulse") && tree.by_id(&preview).is_none())
                    .then_some(())
            },
        );
        request.join().expect("next-bar command");
    });
    app.click(&app.by_id(&live));
    app.until("selecting the landed placement opens Detail", 5.0, |app| {
        (app.tree().by_id("layout.panel.detail")?.toggled == Some(true)).then_some(())
    });
    app.click(&app.by_id("transport.stop"));
}

fn play_from_first_beat(app: &App) -> u64 {
    command(app, json!({"cmd":"set_tempo","bpm":40}));
    app.click(&app.by_id("timeline.play"));
    app.until("the clock advancing in a bar's first beat", 8.0, |app| {
        let tree = app.tree();
        let mut fields = tree.by_id("transport.position")?.name()?.split('.');
        let bar: u64 = fields.next()?.parse().ok()?;
        (fields.next()? == "1" && fields.next()? != "000").then_some(bar)
    })
}

fn with_queued_replacement(app: &App, track: u64, clip: u64, len: u32, interact: impl FnOnce()) {
    let http = app.http.clone();
    let url = app.url("/api/cmd");
    std::thread::scope(|scope| {
        let request = scope.spawn(move || {
            let tx = json!({"at":"next_bar","cmds":[
                {"cmd":"remove_placement","track":track,"start":0},
                {"cmd":"place_clip","clip":clip,"start":0,"len":len}
            ]});
            let reply = http.post(url).send_json(tx).expect("queue replacement");
            assert_eq!(reply.status(), 200);
        });
        interact();
        request.join().expect("next-bar command");
    });
}

#[test]
#[ignore = "clicks a Timeline slot before and after its queued replacement lands"]
fn ci_next_timeline_same_slot_preview() {
    let app = App::start(Opts::default());
    app.fullscreen();
    app.click(&app.by_id("view.timeline"));
    let track = command(&app, json!({"cmd":"add_track","name":"Placed"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let (_, a) = part(&app, track, 7, "Original A", &[36]);
    let (_, b) = part(&app, track, 7, "Replacement B", &[72]);
    let len = 4 * 3840;
    command(
        &app,
        json!({"cmd":"place_clip","clip":a,"start":0,"len":len}),
    );
    let live_id = format!("timeline.placement.{track}.0");
    let preview_id = format!("timeline.preview.{track}.0");
    let detail_a = format!("clip.{a}.name");
    let detail_b = format!("clip.{b}.name");
    let assert_placed = |clip| {
        assert_eq!(
            app.get("/api/project").1["project"]["tracks"][0]["timeline"],
            json!([{"clip":clip,"start":0,"len":len}])
        );
    };
    let landing = format!("API · bar {} · in ", play_from_first_beat(&app) + 1);
    with_queued_replacement(&app, track, b, len, || {
        let tree = app.until("replacement queued for the next bar", 8.0, |app| {
            let tree = app.tree();
            tree.by_id("timeline.upcoming")?
                .name()?
                .strip_prefix(&landing)?;
            Some(tree)
        });
        let live = tree.by_id(&live_id).unwrap();
        let preview = tree.by_id(&preview_id).unwrap();
        assert_eq!(live.name(), Some("Original A"));
        assert_eq!(live.role, "Button");
        assert!(!live.disabled);
        assert_eq!(preview.name(), Some("Queued Replacement B"));
        assert_eq!(preview.role, "Label");
        let [l, t, r, bottom] = live.bounds.unwrap();
        let [pl, pt, pr, pb] = preview.bounds.unwrap();
        assert_eq!([l, r], [pl, pr], "the clips occupy the same interval");
        assert!(
            bottom <= pt || pb <= t,
            "live {live:?} overlaps queued {preview:?}"
        );
        assert_placed(a);
        app.shot("timeline-same-slot-preview");
        app.click(live);
        let preview = app.until("Detail shows A while B remains queued", 5.0, |app| {
            let tree = app.tree();
            let preview = tree.by_id(&preview_id)?;
            (tree.by_id("detail.clip")?.toggled == Some(true)
                && tree.by_id(&detail_a)?.value.as_deref() == Some("Original A"))
            .then(|| preview.clone())
        });
        app.click(&preview);
        let tree = app.tree();
        assert!(tree.by_id(&preview_id).is_some());
        assert!(
            tree.by_id(&detail_b).is_none(),
            "clicking the preview selected B"
        );
    });
    let landed = app.until("Replacement B takes over the live slot", 8.0, |app| {
        let tree = app.tree();
        let live = tree.by_id(&live_id)?;
        (tree.by_id(&preview_id).is_none()
            && tree.by_id("timeline.upcoming").is_none()
            && live.name() == Some("Replacement B"))
        .then(|| live.clone())
    });
    assert_eq!(landed.role, "Button");
    assert!(!landed.disabled);
    assert_placed(b);
    app.click(&landed);
    assert_eq!(app.by_id(&detail_b).value.as_deref(), Some("Replacement B"));
    app.click(&app.by_id("transport.stop"));
}

#[test]
#[ignore = "holds a horizontal Timeline range while a preview above it lands"]
fn ci_next_timeline_range_across_preview_landing() {
    let app = App::start(Opts::default());
    app.fullscreen();
    app.click(&app.by_id("view.timeline"));
    let [top, middle, lower] = ["Top", "Middle", "Lower"].map(|name| {
        command(&app, json!({"cmd":"add_track","name":name}))["created"][0]["track"]
            .as_u64()
            .unwrap()
    });
    let (_, a) = part(&app, top, 7, "Original", &[36]);
    let (_, b) = part(&app, top, 7, "Replacement", &[72]);
    let len = 4 * 3840;
    command(
        &app,
        json!({"cmd":"place_clip","clip":a,"start":0,"len":len}),
    );
    let middle_lane = format!("timeline.track.{middle}.lane");
    let lower_lane = format!("timeline.track.{lower}.lane");
    let range = |track| format!("timeline.track.{track}.range");
    let preview = format!("timeline.preview.{top}.0");
    let live = format!("timeline.placement.{top}.0");

    // Measure both ends of the control drag in the same stopped layout.
    let (from, dy) = app.until(
        "the original placement and both empty Timeline lanes",
        5.0,
        |app| {
            let tree = app.tree();
            if tree.by_id(&live)?.name() != Some("Original") {
                return None;
            }
            let from = tree.by_id(&middle_lane)?;
            let to = tree.by_id(&lower_lane)?;
            Some((from.clone(), to.center()?.1 - from.center()?.1))
        },
    );
    app.drag(&from, 140.0, dy);
    let selected = app.until("the range painted on both tracks", 5.0, |app| {
        let tree = app.tree();
        tree.by_id(&range(middle))?;
        tree.by_id(&range(lower))?;
        Some(tree)
    });
    assert!(selected.by_id(&range(top)).is_none());
    app.click(&from);
    app.until("the lane click clears both ranges", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(&range(middle)).is_none() && tree.by_id(&range(lower)).is_none()).then_some(())
    });

    play_from_first_beat(&app);
    with_queued_replacement(&app, top, b, len, || {
        let lane = app.until("middle lane below the queued clip", 8.0, |app| {
            let tree = app.tree();
            tree.by_id(&preview)?;
            tree.by_id(&middle_lane).cloned()
        });
        app.drag_then(&lane, 140.0, 0.0, || {
            assert!(app.tree().by_id(&preview).is_some(), "drag began too late");
            app.until("replacement lands during the drag", 8.0, |app| {
                let tree = app.tree();
                (tree.by_id(&preview).is_none() && tree.by_id(&live)?.name() == Some("Replacement"))
                    .then_some(())
            });
        });
    });
    // Ranges are painted one frame after the release commits the selection.
    let released = app.tree().frame;
    let tree = app.until("the selection drawn after release", 5.0, |app| {
        let tree = app.tree();
        (tree.frame > released).then_some(tree)
    });
    assert!(
        tree.by_id(&range(lower)).is_none(),
        "horizontal drag selected Lower"
    );
    assert!(
        tree.by_id(&range(top)).is_none(),
        "horizontal drag selected Top"
    );
    app.click(&app.by_id("transport.stop"));
}

mod split_join;

#[test]
#[ignore = "edit Timeline automation on a private display"]
fn ci_timeline_automation() {
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    app.click(&app.by_id("view.timeline"));
    let track = command(&app, json!({"cmd":"add_track","name":"Lead"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let base = format!("timeline.track.{track}");
    let click = |id: &str| app.click(&app.by_id(&format!("{base}.{id}")));
    let lines = || app.get("/api/project").1["project"]["tracks"][0]["automation_lanes"].clone();
    let wait = |what: &str, check: &dyn Fn() -> bool| {
        app.until(what, 10., |_| check().then_some(()));
        let frame = app.tree().frame;
        app.until("paint the committed lane", 5., |a| {
            (a.tree().frame > frame).then_some(())
        });
    };
    click("automation");
    click("lane.target");
    click("lane.target.volume");
    wait("create volume", &|| {
        lines()[0]["target"]["kind"] == "volume"
    });
    let graph = format!("{base}.lane.volume.graph");
    let at = |x: f64, y: f64| {
        let mut node = app.by_id(&graph);
        let [l, t, r, b] = node.bounds.unwrap();
        let x = l + (r - l) * x;
        let y = t + (b - t) * y;
        node.bounds = Some([x, y, x, y]);
        node
    };
    let width = || {
        let [l, _, r, _] = app.by_id(&graph).bounds.unwrap();
        r - l
    };
    app.click(&at(0.5, 0.82));
    wait("add a low point", &|| {
        lines()[0]["points"][1]["value"]
            .as_f64()
            .is_some_and(|v| v < 0.5)
    });
    let before = lines();
    app.drag(&at(0.5, 0.82), -width() * 0.125, -12.);
    wait("move the point on the grid", &|| {
        lines()[0]["points"][1]["tick"].as_u64() < before[0]["points"][1]["tick"].as_u64()
    });
    let moved = lines();
    {
        // Openbox grabs Alt+button to move a window. Hold Alt from the first motion.
        let mut alt = None;
        app.drag_with(
            &at(0.185, 0.6),
            0.,
            -13.,
            || alt = Some(app.hold("alt")),
            || {},
        );
    }
    wait("bend the first segment", &|| {
        lines()[0]["points"][0]["curve"]
            .as_f64()
            .is_some_and(|v| v.abs() > 0.1)
    });
    app.key("ctrl+z");
    wait("a gesture is one Undo", &|| lines() == moved);
    app.drag_then(&at(0.001, 0.5), 0.71 * width(), -9., || {
        let tooltip = app.by_id(&graph).value.unwrap();
        assert!(tooltip.starts_with("23040 · "), "{tooltip}");
    });
    wait("the first point crosses the other one", &|| {
        lines()[0]["points"][1]["tick"] == 23040
    });
    app.key("ctrl+z");
    wait("restore the order before crossing", &|| lines() == moved);
    click("lane.volume.mode");
    click("lane.volume.mode.Touch");
    wait("arm Touch on the lane", &|| lines()[0]["mode"] == "touch");
    click("lane.volume.enabled");
    wait("turn off volume automation", &|| {
        lines()[0]["enabled"] == false
    });
    click("lane.volume.target");
    click("lane.volume.target.pan");
    wait("two independent lanes", &|| {
        lines()[1]["target"]["kind"] == "pan"
    });
    app.shot("timeline-automation");
    app.key("a");
    wait("hide automation", &|| app.tree().by_id(&graph).is_none());
    app.key("a");
    app.by_id(&graph);
    app.drag_then(&at(0.75, 0.5), 10., -16., || {
        let replacement = json!({
            "cmd":"set_timeline_automation", "track":track,
            "target":{"kind":"volume"}, "points":[{"tick":23,"value":0.2}]
        });
        command(&app, replacement);
        wait("a competing edit replaces the line", &|| {
            lines()[0]["points"][0]["tick"] == 23
        });
    });
    let updated = lines();
    assert_eq!(updated[0]["points"].as_array().unwrap().len(), 1);
    assert_eq!(updated[0]["points"][0]["tick"], 23);
    app.resize(800, 500);
    let pan = format!("{base}.lane.pan.remove");
    let visible = |a: &App| {
        let tree = a.tree();
        let bounds = tree.by_id(&pan)?.bounds?;
        a.client_contains(bounds, tree.pixels_per_point)
            .then_some(())
    };
    let top = app.by_id(&format!("{base}.lane"));
    for _ in 0..6 {
        if visible(&app).is_some() {
            break;
        }
        app.scroll_down(&top);
    }
    app.until("pan controls fit the small window", 5., visible);
    let mut previous = None;
    app.until("the pan controls to stop scrolling", 5., |a| {
        let tree = a.tree();
        let bounds = tree.by_id(&pan)?.bounds?;
        if let Some((frame, b)) = previous
            && bounds == b
        {
            return (tree.frame > frame + 2).then_some(());
        }
        previous = Some((tree.frame, bounds));
        None
    });
    app.shot("timeline-automation-small");
    click("lane.pan.remove");
    wait("remove pan", &|| {
        lines().as_array().is_some_and(|l| l.len() == 1)
    });
}

#[test]
#[ignore = "write fader and pan automation together on a private display"]
fn ci_timeline_write() {
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    app.click(&app.by_id("view.timeline"));
    command(&app, json!({"cmd":"add_track","name":"Lead"}));
    for (target, mode, value) in [("volume", "touch", 1.), ("pan", "latch", 0.)] {
        command(
            &app,
            json!({"cmd":"set_timeline_automation","track":0,
            "target":{"kind":target},"mode":mode,"points":[{"tick":0,"value":value}]}),
        );
    }
    command(
        &app,
        json!({"cmd":"set_loop_region","region":{"start":384,"end":15360}}),
    );
    command(&app, json!({"cmd":"set_loop_enabled","enabled":false}));
    let project = || app.get("/api/project").1;
    let track = || project()["project"]["tracks"][0].clone();
    let before = track();
    // The brace is painted only after both lanes have replaced the initial track.
    app.by_id("timeline.loop.region");
    app.click(&app.by_id("timeline.track.0.automation"));
    app.by_id("timeline.track.0.lane.pan.graph");
    app.mixer();
    let arm = "transport.arm_automation";
    app.click(&app.by_id(arm));
    app.until("automation is armed", 5., |a| {
        (a.tree().by_id(arm)?.toggled == Some(true)).then_some(())
    });
    for (id, flag) in [
        ("timeline.punch.in", "punch_in"),
        ("timeline.punch.out", "punch_out"),
    ] {
        app.click(&app.by_id(id));
        app.until(
            "the armed automation pass follows the punch switches",
            5.,
            |a| {
                (project()["performance"]["automation_arm"][flag] == true
                    && a.tree().by_id(id)?.toggled == Some(true))
                .then_some(())
            },
        );
    }
    app.click(&app.by_id("timeline.play"));
    app.until("start a pass", 5., |_| {
        (project()["performance"]["playing"] == true).then_some(())
    });
    app.drag_then(&app.by_id("mixer.track.0.gain"), 0., 24., || {
        app.until("show the live fader gesture", 5., |a| {
            let tree = a.tree();
            (tree
                .by_id("timeline.track.0.lane.volume.graph")?
                .value
                .as_deref()
                == Some("Writing"))
            .then_some(())
        });
        assert_eq!(
            app.by_id("mixer.track.0.automation").name(),
            Some("Volume · Touch")
        );
        app.shot("writing-volume");
    });
    app.until("Touch returns on release", 5., |a| {
        (a.tree()
            .by_id("timeline.track.0.lane.volume.graph")?
            .value
            .as_deref()
            == Some("Touch"))
        .then_some(())
    });
    app.drag(&app.by_id("mixer.track.0.pan"), 25., 0.);
    app.until("Latch stays held after release", 5., |a| {
        (a.tree()
            .by_id("timeline.track.0.lane.pan.graph")?
            .value
            .as_deref()
            == Some("Writing"))
        .then_some(())
    });
    assert_eq!(track(), before);
    app.click(&app.by_id("transport.stop"));
    app.until("commit both lanes", 5., |_| {
        let t = track();
        let lines = t["automation_lanes"].as_array()?;
        (lines.len() == 2
            && lines
                .iter()
                .all(|l| l["points"].as_array().is_some_and(|p| p.len() > 1)))
        .then_some(())
    });
    let recorded = track();
    assert_eq!(recorded["mix"], before["mix"]);
    let points = |i: usize| {
        recorded["automation_lanes"][i]["points"]
            .as_array()
            .unwrap()
    };
    assert!(
        points(0)
            .iter()
            .any(|p| p["value"].as_f64().unwrap() < 0.95)
    );
    assert_eq!(points(0).last().unwrap()["value"], 1.);
    for pt in points(0) {
        if pt["value"] != 1. {
            assert!((384..15360).contains(&pt["tick"].as_u64().unwrap()));
        }
    }
    assert!(
        points(1)
            .iter()
            .any(|p| p["value"].as_f64().unwrap().abs() > 0.05)
    );
    app.key("ctrl+z");
    app.until("restore both lanes in one Undo", 5., |_| {
        (track() == before).then_some(())
    });
    app.key("ctrl+shift+z");
    app.until("restore the pass", 5., |_| {
        (track() == recorded).then_some(())
    });
}

#[test]
#[ignore = "write a live plugin parameter and a return level on a private display"]
fn ci_timeline_write_controls() {
    let app = App::start(Opts {
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    let click = |id: &str| app.click(&app.by_id(id));
    command(
        &app,
        json!({"cmds":[
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_bus","name":"Plate"},
            {"cmd":"set_send","track":0,"bus":1,"level":0.4},
            {"cmd":"set_instrument","track":0,"plugin":crate::app::SINE},
            {"cmd":"set_timeline_automation","track":0,"target":{"kind":"parameter","id":1},"mode":"touch","points":[{"tick":0,"value":0.5}]},
            {"cmd":"set_timeline_automation","track":0,"target":{"kind":"send","bus":1},"mode":"read","points":[{"tick":0,"value":0.4}]}
        ]}),
    );
    click("track.0.select");
    app.by_id("device.0.param.1");
    app.mixer();
    let track = || app.get("/api/project").1["project"]["tracks"][0].clone();
    let send = "mixer.track.0.send.1.level";
    app.drag(&app.by_id(send), 0., -27.);
    app.until(
        "a manual adjustment turns off only the send lane",
        5.,
        |_| {
            let t = track();
            let lanes = t["automation_lanes"].as_array()?;
            (lanes[0]["enabled"] == false
                && lanes[1]["enabled"] == true
                && t["sends"][0]["level"].as_f64()? > 0.4)
                .then_some(())
        },
    );
    command(
        &app,
        json!({"cmd":"set_timeline_automation","track":0,"target":{"kind":"send","bus":1},"enabled":true,"mode":"latch"}),
    );
    click("view.timeline");
    app.by_id("timeline.track.0.automation");
    if app.by_id("layout.panel.detail").toggled == Some(false) {
        click("layout.panel.detail");
    }
    app.by_id("device.0.param.1");
    let before = track();
    click("transport.arm_automation");
    app.until("arm for automation", 5., |a| {
        (a.tree().by_id("transport.arm_automation")?.toggled == Some(true)).then_some(())
    });
    click("timeline.play");
    click("timeline.track.0.automation");
    let graph = "timeline.track.0.lane.instrument.1.graph";
    app.until("a writable parameter lane", 5., |a| {
        (a.tree().by_id(graph)?.value.as_deref() == Some("Touch")).then_some(())
    });
    app.drag_then(&app.by_id("device.0.param.1"), 0., -31., || {
        app.until("record the instrument knob", 5., |a| {
            (a.tree().by_id(graph)?.value.as_deref() == Some("Writing")).then_some(())
        });
    });
    app.until("resume the parameter curve", 5., |a| {
        (a.tree().by_id(graph)?.value.as_deref() == Some("Touch")).then_some(())
    });
    app.mixer();
    let label = "mixer.track.0.automation";
    app.drag(&app.by_id(send), 0., -25.);
    app.until("hold the send after release", 5., |a| {
        (a.tree().by_id(label)?.name()? == "Send · Latch").then_some(())
    });
    app.shot("writing-controls");
    assert_eq!(track(), before);
    click("transport.arm_automation");
    app.until("disarm commits both lanes and keeps playing", 5., |a| {
        let p = a.get("/api/project").1;
        let t = &p["project"]["tracks"][0];
        let lines = t["automation_lanes"].as_array()?;
        (a.tree().by_id("transport.arm_automation")?.toggled == Some(false)
            && p["performance"]["playing"] == true
            && lines.iter().all(|l| {
                l["points"]
                    .as_array()
                    .is_some_and(|pts| pts.iter().any(|pt| pt["value"].as_f64().unwrap() > 0.51))
            }))
        .then_some(())
    });
    assert_eq!(track()["sends"], before["sends"]);
    assert_eq!(track()["instrument"], before["instrument"]);
    click("transport.stop");
    app.key("ctrl+z");
    app.until("one Undo restores both automation lines", 5., |_| {
        (track() == before).then_some(())
    });
}

#[test]
#[ignore = "pin, move and retune an imported loop on a private display"]
fn ci_edit_audio_warp() {
    use crate::producer::project;
    use kapellmeister::audio::capture::{Recording, wav};
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    let samples = (0..240000)
        .map(|i| {
            let t = (i % 30000) as f32 / 48000.;
            (std::f32::consts::TAU * 110. * t).cos() * 0.8 * (-12. * t).exp()
        })
        .collect();
    std::fs::write(
        app.dir.join("home/Break.wav"),
        wav(&Recording {
            sample_rate: 48000,
            samples,
        }),
    )
    .unwrap();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.timeline");
    app.expand_rail("browser");
    click("browser.group.files");
    let file = app.by_id("audio.file.Break.wav");
    let (x, y) = file.center().unwrap();
    let (tx, ty) = app.by_id("timeline.append").center().unwrap();
    app.drag(&file, tx - x, ty - y);
    let clip = |a: &App| project(a)["tracks"][0]["clips"][0].clone();
    let warp = |a: &App| clip(a)["audio"]["warp"].clone();
    let start = app.until("eight detected beats", 10., |a| {
        let track = &project(a)["tracks"][0];
        let place = &track["timeline"][0];
        (place["len"] == 7680)
            .then(|| place["start"].as_u64())
            .flatten()
    });
    click(&format!("timeline.placement.0.{start}"));
    let painted = || {
        let sent = app.tree().frame;
        app.until("paint warp change", 5., |a| {
            (a.tree().frame > sent).then_some(())
        });
    };
    let pins = "clip.1.audio.pins";
    let pin = "clip.1.audio.pin.120000";
    let at = |id: &str| app.by_id(id).center().unwrap().0;
    let original = warp(&app);
    assert_eq!(original["bpm"], 96.);
    assert_eq!(original["mode"], "beats");
    app.double_click(&app.by_id(pins));
    let before = at(pin);
    let beat = (at("clip.1.audio.brace.end") - at("clip.1.audio.brace.start")) / 8.;
    assert_eq!(warp(&app)["markers"][0]["tick"], 3840);
    app.drag_then(&app.by_id(pin), -beat, 0., || {
        app.shot("warp-drag");
    });
    app.until("the marker maps beat five to beat four", 5., |a| {
        (warp(a)["markers"][0] == json!({"frame":120000,"tick":2880})
            && (a.tree().by_id(pin)?.center()?.0 - before + beat).abs() < 2.)
            .then_some(())
    });
    painted();
    app.shot("warp-marker");
    app.key("ctrl+z");
    app.until("undo whole marker drag", 5., |a| {
        (warp(a)["markers"][0]["tick"] == 3840
            && (a.tree().by_id(pin)?.center()?.0 - before).abs() < 1.)
            .then_some(())
    });
    painted();
    app.drag_then(&app.by_id(pin), beat, 0., || {
        command(
            &app,
            json!({"cmd":"edit_audio_clip","clip":1,"reverse":true}),
        );
        app.until("replacement while dragging", 5., |a| {
            (a.tree().by_id("clip.1.audio.brace.start")?.center()?.0 > before).then_some(())
        });
    });
    app.key("ctrl+z");
    app.until("no stale move committed after reversal", 5., |a| {
        (clip(a)["audio"]["reverse"] == false && warp(a)["markers"][0]["tick"] == 3840)
            .then_some(())
    });
    painted();
    app.right_click(&app.by_id(pin));
    app.until("remove a pin", 5., |a| {
        (warp(a) == original && a.tree().by_id(pin).is_none()).then_some(())
    });
    painted();
    click("clip.1.audio.half");
    app.until("half source tempo", 5., |a| {
        (warp(a)["bpm"] == 48.).then_some(())
    });
    painted();
    click("clip.1.audio.double");
    app.until("double source tempo", 5., |a| {
        (warp(a)["bpm"] == 96.).then_some(())
    });
    painted();
    for mode in ["tones", "texture", "re-pitch", "beats"] {
        click("clip.1.audio.mode");
        click(&format!("clip.1.audio.mode.{mode}"));
        app.until("retune controls follow mode", 5., |a| {
            (warp(a)["mode"] == mode.replace('-', "")
                && a.tree().by_id("clip.1.audio.transpose").is_some() == (mode != "re-pitch"))
                .then_some(())
        });
        painted();
    }
    app.drag(&app.by_id("clip.1.audio.transpose"), 0., -16.);
    app.until("raise pitch", 5., |a| {
        (warp(a)["transpose"].as_i64()? > 0).then_some(())
    });
    painted();
    app.drag(&app.by_id("clip.1.audio.detune"), 0., 12.);
    app.until("lower fine tuning", 5., |a| {
        (warp(a)["detune"].as_i64()? < 0).then_some(())
    });
    painted();
    click("clip.1.audio.warp");
    app.until("native playback hides pins", 5., |a| {
        (warp(a)["enabled"] == false && a.tree().by_id(pins).is_none()).then_some(())
    });
    painted();
    click("clip.1.audio.warp");
    app.by_id(pins);
    app.resize(800, 500);
    app.by_id(pins);
    app.shot("warp-minimum");
}

#[test]
#[ignore = "edit a stereo recording on the Timeline and in Detail on a private display"]
fn ci_edit_audio_clip() {
    use crate::producer::project;
    use std::fs;
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    // Two different envelopes make channel order and reversal visible.
    let rate = 48000u32;
    let frames = rate * 8;
    let mut wav=b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xbb\0\0\0\xee\x02\0\x04\0\x10\0data\0\0\0\0".to_vec();
    wav[4..8].copy_from_slice(&(36 + frames * 4).to_le_bytes());
    wav[40..44].copy_from_slice(&(frames * 4).to_le_bytes());
    for i in 0..frames {
        let t = f64::from(i) / f64::from(rate);
        let value = (t * 220. * std::f64::consts::TAU).sin() * 26000.;
        for env in [(-6. * (t * 2.).fract()).exp(), (t * 3.).sin().abs()] {
            wav.extend_from_slice(&((value * env) as i16).to_le_bytes());
        }
    }
    fs::write(app.dir.join("home/Pulse.wav"), wav).unwrap();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.timeline");
    app.expand_rail("browser");
    click("browser.group.files");
    let file = app.by_id("audio.file.Pulse.wav");
    let (x, y) = file.center().unwrap();
    let (tx, ty) = app.by_id("timeline.append").center().unwrap();
    app.drag(&file, tx - x, ty - y);
    let start = app.until("audio placement", 10., |a| {
        project(a)["tracks"][0]["timeline"][0]["start"].as_u64()
    });
    let place = format!("timeline.placement.0.{start}");
    click(&place);
    let prefix = format!("{place}.audio");
    let audio = |a: &App| project(a)["tracks"][0]["clips"][0]["audio"].clone();
    app.by_id("clip.1.audio.waveform");
    app.shot("audio-clip");
    let before = audio(&app);
    let gain = format!("{prefix}.gain");
    let original_y = app.by_id(&gain).center().unwrap().1;
    let painted = || {
        let sent = app.tree().frame;
        app.until("paint committed audio", 5., |a| {
            (a.tree().frame > sent).then_some(())
        });
    };
    app.drag_then(&app.by_id(&gain), 0., 4., || {
        app.shot("audio-held");
    });
    app.until("lower clip gain", 5., |a| {
        (audio(a)["gain"].as_f64()? < 0.9).then_some(())
    });
    app.key("ctrl+z");
    app.until("Undo restores the whole gain gesture", 5., |a| {
        (audio(a) == before).then_some(())
    });
    app.until("restored gain control", 5., |a| {
        (a.tree().by_id(&gain)?.center()?.1 == original_y).then_some(())
    });
    painted();
    // An intervening command owns the new source, even with the same clip and placement.
    app.drag_then(&app.by_id(&gain), 0., 10., || {
        command(&app, json!({"cmd":"edit_audio_clip","clip":1,"gain":0.5}));
        app.until("paint incoming clip gain while held", 5., |a| {
            (a.tree().by_id(&gain)?.center()?.1 > original_y + 1.).then_some(())
        });
    });
    app.key("ctrl+z");
    app.until(
        "Undo reaches the incoming command, no stale drag",
        5.,
        |a| (audio(a) == before && a.tree().by_id(&gain)?.center()?.1 == original_y).then_some(()),
    );
    painted();
    let fade = format!("{prefix}.fade.in");
    app.drag(&app.by_id(&fade), 40., 0.);
    app.until("audio fade", 5., |a| {
        (audio(a)["fade_in"]["ticks"].as_u64()? > 0).then_some(())
    });
    painted();
    app.drag(&app.by_id(&format!("{fade}.curve")), 0., -6.);
    app.until("bend fade", 5., |a| {
        (audio(a)["fade_in"]["curve"].as_f64()? > 0.).then_some(())
    });
    painted();
    click("clip.1.audio.loop");
    app.until("loop on", 5., |a| {
        (audio(a)["looped"] == true).then_some(())
    });
    painted();
    click("clip.1.audio.reverse");
    app.until("reverse on", 5., |a| {
        (audio(a)["reverse"] == true).then_some(())
    });
    let trim = "clip.1.audio.brace.start";
    app.until("start handle after reversal", 5., |a| {
        (a.tree().by_id(trim)?.center()?.0 > a.tree().by_id("clip.1.audio.brace.end")?.center()?.0)
            .then_some(())
    });
    app.drag(&app.by_id(trim), -80., 0.);
    app.until("start moves in source frames", 5., |a| {
        (audio(a)["start"].as_u64()? > 0).then_some(())
    });
    painted();
    app.shot("audio-trim");
    let slider = "clip.1.audio.gain";
    app.drag(&app.by_id(slider), -20., 0.);
    app.until("Detail changes the clip gain", 5., |a| {
        (audio(a)["gain"].as_f64()? < 0.7).then_some(())
    });
    app.key("ctrl+z");
    app.until("one Undo restores Detail gain", 5., |a| {
        (audio(a)["gain"].as_f64()? == 1.).then_some(())
    });
    painted();
    app.resize(800, 500);
    app.by_id("clip.1.audio.waveform");
    app.shot("audio-trim-minimum");

    app.fullscreen();
    let saved = project(&app);
    let digest = saved["tracks"][0]["clips"][0]["audio"]["media"]["sha256"]
        .as_str()
        .unwrap();
    let (status, result) = app.post("/api/projects/checkpoint", json!({"name":"Trims"}));
    assert_eq!(status, 200, "{result}");
    let file = fs::read_dir(app.dir.join("data/projects"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join("media").join(format!("{digest}.wav")))
        .find(|path| path.is_file())
        .unwrap();
    fs::remove_file(&file).unwrap();
    app.restart();
    click("view.timeline");
    let locate = format!("{place}.locate");
    let button = app.by_id(&locate);
    app.shot("audio-missing");
    app.click(&button);
    click("audio.file.Pulse.wav");
    app.until("Locate restores the trimmed clip", 10., |a| {
        (file.is_file() && a.tree().by_id(&locate).is_none() && a.tree().by_id(&place).is_some())
            .then_some(())
    });
    assert_eq!(project(&app), saved);
}

#[test]
#[ignore = "private PulseAudio input through a live audio track"]
fn ci_audio_input_monitor() {
    use crate::sound;
    let app = App::start(Opts {
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.timeline");
    click("menu.create");
    click("menu.create.audio_track");
    let input = "timeline.track.0.input";
    click("timeline.track.0.arm");
    click("timeline.track.0.input.search");
    app.type_text("pulse");
    click("timeline.track.0.input.device.alsa:pulse");
    app.until("Auto waits for the arm switch", 5., |a| {
        a.tree()
            .by_id(input)?
            .name()?
            .contains("Auto")
            .then_some(())
    });
    let source = || app.get("/api/project").1["performance"]["arming"]["audio"]["0"].clone();
    let original = source();
    assert_eq!(original["channel"], 1);
    let channel = "timeline.track.0.input.channel";
    let change = |id: &str| {
        let mut selected = original.clone();
        selected["device"] = json!(id);
        command(
            &app,
            json!({"cmd":"set_audio_input","track":0,"input":selected}),
        );
        app.until("paint incoming device", 5., |a| {
            let tree = a.tree();
            tree.find(id).map(|_| ())
        });
    };
    app.drag_then(&app.by_id(channel), 36., 0., || {
        assert_eq!(
            source(),
            original,
            "dragging must not open intermediate channels"
        );
        change("replacement");
    });
    let stable = || {
        let sent = app.tree().frame;
        app.until("refreshed selection", 5., |a| {
            (a.tree().frame > sent).then_some(())
        });
        assert_eq!(source()["channel"], 1, "stale channel edit");
    };
    stable();
    click(channel);
    app.key("ctrl+a");
    app.type_text("5");
    change("alsa:pulse");
    app.key("Return");
    stable();
    app.drag(&app.by_id(channel), 24., 0.);
    // The drag preview can show the new number before its input owns the field.
    let displayed = |channel_number: u64| {
        let tree = app.tree();
        let number = channel_number.to_string();
        let label = format!("In {number} · Auto");
        (tree.by_id(input)?.name()? == label && tree.by_id(channel)?.value.as_deref()? == number)
            .then_some(())
    };
    app.until("release commits the new channel", 5., |_| {
        displayed(source()["channel"].as_u64().filter(|n| *n > 1)?)
    });
    click(channel);
    app.key("ctrl+a");
    app.type_text("1");
    app.key("Return");
    app.until("channel one restored", 5., |_| {
        (source() == original).then_some(())?;
        displayed(1)
    });
    app.key("Escape");
    assert!(!app.has_microphone_stream());
    click("timeline.track.0.arm");
    app.until("arming opens only the private microphone", 5., |a| {
        a.has_microphone_stream().then_some(())
    });
    let hear = || {
        let recorder = app.start_recording();
        app.speak(&sound::sine(440., 0.6));
        app.stop_recording(recorder)
    };
    let on = hear();
    assert!(sound::peak(&on) > 0.1);
    let pitch = sound::pitch_hz(sound::loudest(&on, 9600), sound::RATE).unwrap();
    assert!((pitch - 440.).abs() < 5., "{pitch}");
    click(input);
    app.by_id("timeline.track.0.input.level");
    app.shot("audio-input");
    click("timeline.track.0.input.Off");
    app.until("silent monitor", 5., |a| {
        a.tree().by_id(input)?.name()?.contains("Off").then_some(())
    });
    app.key("Escape");
    assert!(sound::peak(&hear()) < 0.001);
    click("timeline.track.0.arm");
    app.until("disarming closes capture", 5., |a| {
        (!a.has_microphone_stream()).then_some(())
    });
    click(input);
    click("timeline.track.0.input.In");
    app.key("Escape");
    app.until("In monitors without arming", 5., |a| {
        a.has_microphone_stream().then_some(())
    });
    assert!(sound::peak(&hear()) > 0.1);
    app.resize(800, 500);
    click(input);
    app.by_id("timeline.track.0.input.clear");
    app.shot("audio-input-minimum");
    click("timeline.track.0.input.clear");
    app.until("disconnect closes capture", 5., |a| {
        (!a.has_microphone_stream()).then_some(())
    });
}

#[test]
#[ignore = "private microphone, punch, original takes and a saved audio comp"]
fn ci_audio_record_takes() {
    use crate::sound;
    use std::fs;
    let app = App::start(Opts {
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.timeline");
    command(&app, json!({"cmd":"set_tempo","bpm":120}));
    for id in 0..2 {
        command(
            &app,
            json!({"cmd":"add_audio_track","name":format!("Voice {id}")}),
        );
        command(
            &app,
            json!({"cmd":"set_audio_input","track":id,"input":{"device":"alsa:pulse","channel":1,"monitor":"off"}}),
        );
        command(&app, json!({"cmd":"arm_track","track":id,"armed":true}));
    }
    app.until("microphone open", 5., |a| {
        a.has_microphone_stream().then_some(())
    });
    command(
        &app,
        json!({"cmd":"set_loop_region","region":{"start":3840,"end":7680}}),
    );
    app.until("brace ready", 5., |a| {
        (a.tree().by_id("timeline.loop.enabled")?.toggled == Some(true)).then_some(())
    });
    for id in ["timeline.punch.in", "timeline.punch.out"] {
        click(id);
        app.until(id, 5., |a| {
            (a.tree().by_id(id)?.toggled == Some(true)).then_some(())
        });
    }
    click("transport.record_timeline");
    app.by_id("timeline.record.0.1");
    app.speak(&sound::sine(220., 0.4));
    for (n, freq) in [(1, 440.), (2, 660.)] {
        let label = format!("Take {n} · Recording");
        app.until(&label, 6., |a| {
            let tree = a.tree();
            for track in 0..2 {
                if tree
                    .by_id(&format!("timeline.record.{track}.{n}"))?
                    .name()?
                    != label
                {
                    return None;
                }
            }
            Some(())
        });
        app.speak(&sound::sine(freq, 0.65));
    }
    // Encoding a full-screen PNG can outlast the remainder of the second loop.
    app.shot_then("recording-audio", || click("transport.stop"));
    let tracks = |a: &App| a.get("/api/project").1["project"]["tracks"].clone();
    let recorded = app.until("both tracks have two audio takes", 8., |a| {
        let t = tracks(a);
        for id in 0..2 {
            if t[id]["clips"][0]["comp"]["takes"].as_array()?.len() != 2 {
                return None;
            }
        }
        Some(t)
    });
    let dir = app.dir.join("data/projects");
    let samples = |media: &serde_json::Value| {
        let sha = media["sha256"].as_str().unwrap();
        let file = app.until("synced recording", 5., |_| {
            fs::read_dir(&dir)
                .ok()?
                .flatten()
                .map(|e| e.path().join("media").join(format!("{sha}.wav")))
                .find(|p| p.is_file())
        });
        let bytes = fs::read(file).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
        let (stereo, remainder) = bytes[44..].as_chunks::<8>();
        assert!(remainder.is_empty());
        let frames = stereo
            .iter()
            .map(|p| f32::from_le_bytes(p[..4].try_into().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), 2 * rate as usize);
        (frames, rate)
    };
    for id in 0..2 {
        assert_eq!(recorded[id]["timeline"][0]["start"], 3840);
        let clip = &recorded[id]["clips"][0];
        let takes = &clip["comp"]["takes"];
        for (i, pitch) in [(0, 440.), (1, 660.)] {
            let (pcm, rate) = samples(&takes[i]["audio"]);
            let hz = sound::pitch_hz(sound::loudest(&pcm, 9600), rate).unwrap();
            assert!((hz - pitch).abs() < 5., "{hz}");
        }
        assert_eq!(clip["audio"]["media"], takes[1]["audio"]);
    }
    app.key("ctrl+z");
    app.until("one Undo removes both audio parts", 5., |a| {
        let t = tracks(a);
        (0..2)
            .all(|i| t[i]["clips"].as_array().is_some_and(Vec::is_empty))
            .then_some(())
    });
    app.key("ctrl+shift+z");
    app.until("recovered both audio parts", 5., |a| {
        (tracks(a) == recorded).then_some(())
    });
    let clip = &recorded[0]["clips"][0];
    command(
        &app,
        json!({"cmd":"pick_take","clip":clip["id"],"take":1,"from":0,"to":1920}),
    );
    let assembled = tracks(&app);
    let (pcm, rate) = samples(&assembled[0]["clips"][0]["audio"]["media"]);
    let hz = sound::pitch_hz(sound::loudest(&pcm, 9600), rate).unwrap();
    assert!((hz - 440.).abs() < 5., "{hz}");
    app.shot("audio-takes");
    let (status, result) = app.post(
        "/api/projects/checkpoint",
        json!({"name":"Both microphones"}),
    );
    assert_eq!(status, 200, "{result}");
    app.restart();
    assert_eq!(tracks(&app), assembled);
    command(
        &app,
        json!({"cmd":"delete_take","clip":clip["id"],"take":2}),
    );
    assert_eq!(
        tracks(&app)[0]["clips"][0]["audio"]["media"],
        clip["comp"]["takes"][0]["audio"]
    );
}
