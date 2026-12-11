use crate::{
    app::{App, Opts},
    window::command,
};
use serde_json::json;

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
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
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
