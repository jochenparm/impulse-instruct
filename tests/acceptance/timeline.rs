use crate::{
    app::{App, Opts},
    window::command,
};
use serde_json::json;

#[test]
#[ignore = "edits the Timeline tempo and meter maps in the real window"]
fn ci_next_timeline_tempo_and_meter() {
    let app = App::start(Opts::default());
    let click = |id: &str| app.click(&app.by_id(id));
    let arrange = |submenu: &str| {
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

    // At 960 PPQ, one 4/4 bar and one 7/8 bar put bar 3 at 7200.
    arrange("timeline.tempo");
    field("timeline.tempo.bar", "3");
    field("timeline.tempo.bpm", "96");
    click("timeline.tempo.ramp");
    click("timeline.tempo.set");
    let ramp = json!([{"tick":7200,"bpm":96.0,"ramp":true}]);
    expect_map("tempo_changes", ramp.clone());
    let meter = app.by_id("timeline.meter.marker.3");
    let tempo = app.by_id("timeline.tempo.marker.7200");
    assert_eq!(meter.name(), Some("5/4"));
    assert_eq!(tempo.name(), Some("96.0 BPM"));
    assert!((meter.bounds.unwrap()[0] - tempo.bounds.unwrap()[0]).abs() < 1.0);
    app.shot("timeline-ramp-and-meters");

    click("timeline.tempo.marker.7200");
    assert_eq!(app.by_id("timeline.tempo.ramp").toggled, Some(true));
    click("timeline.tempo.ramp");
    click("timeline.tempo.set");
    expect_map("tempo_changes", json!([{"tick":7200,"bpm":96.0}]));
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
    click("timeline.zoom.out");
    click("timeline.zoom.out");
    app.shot("timeline-ramp-and-meters-narrow");
    click("timeline.tempo.marker.7200");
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
    // Both Scenes and Timeline expose track.add, at different positions.
    let add_track = app.until("the Timeline add-track button", 5.0, |app| {
        let tree = app.tree();
        let button = tree.by_id("track.add")?;
        (tree.by_id("view.timeline")?.toggled == Some(true)
            && button.name() == Some("+ Track")
            && button.bounds.is_some())
        .then(|| button.clone())
    });
    app.click(&add_track);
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
    app.drag(&app.by_id("timeline.ruler"), -bar_width * 2.0, 0.0);
    app.until("loop spans bars three and four", 10.0, |app| {
        (app.get("/api/project").1["project"]["loop_region"] == json!({"start":bar*2, "end":bar*4}))
            .then_some(())
    });
    let id = format!("timeline.placement.{t}.{bar}");
    let width = |b: [f64; 4]| b[2] - b[0];
    let before = width(app.by_id(&id).bounds.unwrap());
    let last_chord = format!("timeline.placement.{keys}.{}", bar * 5);
    let far_grip = format!("{last_chord}.resize");
    app.by_id(&far_grip);
    app.click(&app.by_id("timeline.zoom.in"));
    app.until(
        "the placement expands as the timeline zooms in",
        10.0,
        |app| {
            let b = app.tree().by_id(&id)?.bounds?;
            (width(b) > before * 1.1).then_some(())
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
    command(app, json!({"cmd":"set_tempo","bpm":40}));
    app.click(&app.by_id("layout.panel.detail"));
    app.click(&app.by_id("timeline.play"));
    let playing_bar = app.until("the clock advancing in a bar's first beat", 8.0, |app| {
        let tree = app.tree();
        let mut fields = tree.by_id("transport.position")?.name()?.split('.');
        let bar: u64 = fields.next()?.parse().ok()?;
        (fields.next()? == "1" && fields.next()? != "000").then_some(bar)
    });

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
