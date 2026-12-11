//! A Producer proposal appears in Scenes before its single bar-line commit.
use crate::{
    app::{App, Opts},
    producer::{log_since, rev, submit, view},
};
use serde_json::json;

#[test]
#[ignore = "drives a scripted Producer on a virtual display: scripts/acceptance.sh"]
fn ci_next_scene_proposal() {
    let app = App::start(Opts {
        ui: "next",
        script: Some(json!({ "producer": [
            {"calls": [["add_scene", {"name":"Bridge"}],
                       ["set_scene_clip", {"scene":3,"track":0,"clip":1}]]},
            {"text":"The bridge is ready."}
        ]})),
        ..Opts::default()
    });
    let made = submit(
        &app,
        json!([
            {"cmd":"set_tempo","bpm":60},
            {"cmd":"set_meter","num":8,"den":4},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Answer","launch":false},
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"set_owner","track":2,"owner":"Skye"}
        ]),
    );
    assert_eq!(
        made,
        [json!({"track":0}), json!({"clip":1}), json!({"track":2})]
    );
    assert_eq!(app.by_id("mixer.track.2.owner").name(), Some("Skye · idle"));

    app.click(&app.by_id("transport.play"));
    let before = rev(&app);
    app.key("ctrl+k");
    app.type_text("Prepare a bridge");
    app.key("Return");

    let remaining = |app: &App| {
        let tree = app.tree();
        let row = tree.by_id("scene.3.preview")?;
        let cell = tree.by_id("scenes.cell.3.0.preview")?;
        let who = tree.by_id("scenes.upcoming")?.name()?;
        let time = who.strip_prefix("Producer · bar 2 · in ")?;
        if row.name()? != "Bridge"
            || row.value.as_deref()? != format!("Up next · bar 2 · in {time}")
            || cell.value.as_deref()? != who
            || !cell.name()?.ends_with(" · Answer")
        {
            return None;
        }
        let beats = if time == "1 bar" {
            8
        } else {
            time.split_once(' ')?.0.parse::<u32>().ok()?
        };
        Some(beats)
    };
    let first = app.until("the proposed row, clip and landing time", 6.0, remaining);
    let proposed = app.tree();
    assert_eq!(proposed.by_id("scene.3.preview").unwrap().role, "Label");
    assert_eq!(
        proposed.by_id("scenes.cell.3.0.preview").unwrap().role,
        "Label"
    );
    assert!(proposed.by_id("scene.3.launch").is_none());
    assert!(proposed.by_id("scenes.cell.3.0.select").is_none());
    app.shot("producer-scene-preview");
    app.until(
        "the visible countdown advances before landing",
        3.0,
        |app| remaining(app).filter(|beats| *beats > 0 && *beats < first),
    );
    let queued = view(&app);
    assert_eq!(queued["project"]["rev"], before);
    assert!(queued["project"]["scenes"].as_array().unwrap().is_empty());

    app.until(
        "the proposed scene becomes editable at the bar line",
        11.0,
        |app| {
            let tree = app.tree();
            let cell = tree.by_id("scenes.cell.3.0.select")?;
            (cell.name()?.ends_with(" · Answer")
                && tree.by_id("scene.3.preview").is_none()
                && tree.by_id("scenes.upcoming").is_none())
            .then_some(())
        },
    );
    let landed = view(&app);
    assert_eq!(landed["project"]["rev"], before + 1);
    assert_eq!(landed["project"]["scenes"][0]["clips"]["0"], 1);
    let entries = log_since(&app, before);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["author"],
        json!({"kind":"agent","name":"Producer"})
    );
}

#[test]
#[ignore = "drives the track menu in a private window: scripts/acceptance.sh"]
fn ci_next_track_colour_and_unassigned_clips() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let made = submit(
        &app,
        json!([
            {"cmd":"set_tempo","bpm":60},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Intro","launch":false},
            {"cmd":"add_clip","track":0,"name":"Outro","launch":false}
        ]),
    );
    assert_eq!(
        made,
        [json!({"track":0}), json!({"clip":1}), json!({"clip":2})]
    );
    let menu = || {
        // The header remains in the tree underneath its context menu. egui
        // uses the previous frame for hit testing, so reopen it only after
        // the menu has disappeared and the header is in the same place.
        let mut closed = None;
        let header = app.until("the track header is ready for a right-click", 5.0, |a| {
            let tree = a.tree();
            if tree.by_id("track.0.clip.add").is_some() {
                closed = None;
                return None;
            }
            let header = tree.by_id("track.0.select")?;
            let bounds = header.bounds?;
            let previous = closed.replace((tree.frame, bounds))?;
            (previous.0 < tree.frame && previous.1 == bounds).then(|| header.clone())
        });
        app.right_click(&header);
    };
    let click = |id: &str| app.click(&app.by_id(id));
    menu();
    click("track.0.color");
    let jade = app.by_id("track.0.color.6");
    assert_eq!(jade.name(), Some("Jade"));
    app.click(&jade);
    app.until("the track uses Jade", 5.0, |a| {
        (view(a)["project"]["tracks"][0]["color"] == 6).then_some(())
    });
    menu();
    click("clip.1.select");
    app.by_id("clip.1.roll");
    menu();
    click("clip.1.lock");
    app.until("the unassigned Intro is locked", 5.0, |a| {
        (view(a)["project"]["locks"] == json!([{"kind":"clip","id":1}])).then_some(())
    });
    let (status, _) = app.post("/api/cmd", json!({"cmd":"remove_clip","clip":1}));
    assert_eq!(status, 409);
    menu();
    assert_eq!(app.by_id("clip.1.lock").name(), Some("Unlock"));
    click("clip.1.lock");
    app.until("Intro is unlocked", 5.0, |a| {
        view(a)["project"]["locks"]
            .as_array()?
            .is_empty()
            .then_some(())
    });
    menu();
    click("clip.1.launch");
    let playing = |a: &App, id: u64| {
        let p = view(a);
        p["performance"]["playing"] == true && p["performance"]["active"]["0"]["clip"] == id
    };
    app.until("launching Intro starts playback", 5.0, |a| {
        (playing(a, 1) && a.tree().by_id("transport.play")?.toggled == Some(true)).then_some(())
    });
    menu();
    click("clip.2.launch");
    app.until(
        "Outro waits for the next bar while Intro is active",
        5.0,
        |a| {
            (a.tree().by_id("scenes.upcoming")?.name()?.contains("bar 2") && playing(a, 1))
                .then_some(())
        },
    );
    app.until("Outro lands on the bar", 8.0, |a| {
        playing(a, 2).then_some(())
    });
    click("transport.stop");
    menu();
    click("clip.1.remove");
    app.until(
        "deleting Intro retains the other unassigned clip",
        5.0,
        |a| {
            let p = view(a);
            let clips = p["project"]["tracks"][0]["clips"].as_array()?;
            (p["project"]["scenes"].as_array()?.is_empty()
                && clips.len() == 1
                && clips[0]["id"] == 2)
                .then_some(())
        },
    );
}

#[test]
#[ignore = "queues a live scene reassignment on a virtual display: scripts/acceptance.sh"]
fn ci_next_scene_reassignment_keeps_the_landed_clip() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let made = submit(
        &app,
        json!([
            {"cmd":"set_tempo","bpm":40}, {"cmd":"set_meter","num":8,"den":4},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse","launch":false,"notes":[{"start":0,"len":480,"pitch":60}]},
            {"cmd":"add_clip","track":0,"name":"Answer","launch":false,"notes":[{"start":0,"len":240,"pitch":64},{"start":960,"len":240,"pitch":72}]},
            {"cmd":"add_track","name":"Drums"},
            {"cmd":"add_clip","track":3,"name":"Fill","launch":false},
            {"cmd":"add_scene","name":"Verse"},
            {"cmd":"set_scene_clip","scene":5,"track":0,"clip":1},
            {"cmd":"set_scene_clip","scene":5,"track":3,"clip":4}
        ]),
    );
    assert_eq!(
        made,
        [
            json!({"track":0}),
            json!({"clip":1}),
            json!({"clip":2}),
            json!({"track":3}),
            json!({"clip":4}),
            json!({"scene":5})
        ]
    );

    // Lock a different clip and queue its launch in the same transaction:
    // an API caller cannot replace a locked clip assignment.
    app.right_click(&app.by_id("scenes.cell.5.3.select"));
    app.click(&app.by_id("clip.4.lock"));
    app.until("Fill is locked", 5.0, |app| {
        (app.tree().by_id("scenes.cell.5.3.select")?.value.as_deref() == Some("Locked"))
            .then_some(())
    });
    app.click(&app.by_id("transport.play"));
    let http = app.http.clone();
    let url = app.url("/api/cmd");
    std::thread::scope(|scope| {
        let request = scope.spawn(move || {
            let tx = json!({"at":"next_bar","cmds":[
                {"cmd":"set_scene_clip","scene":5,"track":0,"clip":2},
                {"cmd":"launch_clip","clip":4}
            ]});
            let reply = http
                .post(url)
                .config()
                .timeout_global(Some(std::time::Duration::from_secs(18)))
                .build()
                .send_json(tx)
                .expect("queue the replacement and launch");
            assert_eq!(reply.status(), 200);
        });
        let tree = app.until("the conductor publishes both queued changes", 6.0, |app| {
            let tree = app.tree();
            tree.by_id("scenes.upcoming")?;
            Some(tree)
        });
        let body = tree.by_id("scenes.cell.5.0.select").unwrap();
        assert_eq!(
            body.name(),
            Some("Verse · Keys · Pulse"),
            "the live cell must still name its actual target"
        );
        let launch = tree.by_id("scenes.cell.5.0.launch").unwrap();
        assert_eq!(launch.name(), Some("Launch Pulse"));
        let mini = tree.by_id("scenes.cell.5.0.miniature").unwrap();
        assert_eq!(mini.name(), Some("Notes in Pulse"));
        assert_eq!(mini.role, "Image");
        assert_eq!(
            mini.value
                .as_deref()
                .and_then(|v| v.split_whitespace().next()),
            Some("1")
        );
        let preview = tree.by_id("scenes.cell.5.0.preview").unwrap();
        assert_eq!(preview.role, "Label");
        assert_eq!(preview.name(), Some("Verse · Keys · Answer"));
        assert!(preview.value.as_deref().unwrap().contains("in "));
        let [pl, pt, pr, pb] = preview.bounds.unwrap();
        for live in [body, launch, mini] {
            let [l, t, r, b] = live.bounds.unwrap();
            assert!(
                r <= pl || pr <= l || b <= pt || pb <= t,
                "prepared and live bounds overlap: {live:?}"
            );
        }
        let fill = tree
            .by_id("scenes.cell.5.3.select")
            .unwrap()
            .value
            .as_deref()
            .unwrap();
        assert!(
            fill.to_lowercase().contains("locked") && fill.contains("in "),
            "{fill}"
        );
        assert_eq!(
            tree.by_id("scenes.cell.5.3.locked").unwrap().name(),
            Some("Locked")
        );
        app.click(body);
        app.until(
            "selecting the live body opens Pulse in Detail",
            4.0,
            |app| app.tree().by_id("clip.1.steps").cloned(),
        );
        assert_eq!(view(&app)["project"]["scenes"][0]["clips"]["0"], 1);
        app.shot("landed-and-prepared-clips");
        request.join().unwrap();
    });
    app.until("Answer takes over only after landing", 16.0, |app| {
        let tree = app.tree();
        (tree.by_id("scenes.cell.5.0.preview").is_none()
            && tree.by_id("scenes.cell.5.0.select")?.name()? == "Verse · Keys · Answer"
            && tree.by_id("scenes.cell.5.0.launch")?.name()? == "Launch Answer"
            && tree.by_id("scenes.cell.5.0.miniature")?.name()? == "Notes in Answer")
            .then_some(())
    });
    assert_eq!(view(&app)["project"]["scenes"][0]["clips"]["0"], 2);
}
