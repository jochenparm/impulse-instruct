//! Watch a scripted band prepare its next scene, then change the room's heat.
use crate::{
    app::{App, Opts, SINE},
    window::command,
};
use serde_json::json;

fn heat(app: &App, pct: u8) {
    app.click(&app.by_id("stage.heat.value"));
    app.key("ctrl+a");
    app.type_text(&format!("{pct}\n"));
    app.until("Stage displays the heat selected in the window", 5.0, |a| {
        let t = a.tree();
        (t.by_id("stage.heat")?
            .value
            .as_deref()?
            .parse::<u8>()
            .ok()?
            == pct)
            .then_some(())
    });
}

#[test]
#[ignore = "the real Stage and a scripted player on Xvfb"]
fn ci_next_stage_draft() {
    let app = App::start(Opts {
        private_midi: true,
        script: Some(json!({
            "producer": [
                {"calls":[["plan_section",{"scene":3,"briefs":[{"player":"Drummer","task":"Write a backbeat."}]}]]},
                {"text":"Chorus next."}
            ],
            "player": [
                {"calls":[["write_part",{"track":0,"name":"Backbeat","bars":1,
                    "notes":[{"start":960,"len":240,"pitch":38},{"start":2880,"len":240,"pitch":38}]}]]},
                {"text":"Backbeat ready.", "delay_ms":3000}
            ]
        })),
        ..Opts::default()
    });
    command(
        &app,
        json!({"cmds":[
            {"cmd":"add_track","name":"Drums","role":"drums"},
            {"cmd":"add_clip","track":0,"name":"Pulse","bars":1,"launch":true},
            {"cmd":"add_scene","name":"Verse"},
            {"cmd":"set_scene_clip","scene":2,"track":0,"clip":1},
            {"cmd":"add_scene","name":"Chorus"},
            {"cmd":"set_owner","track":0,"owner":"Drummer"}
        ]}),
    );
    app.click(&app.by_id("view.stage"));
    heat(&app, 20);
    app.click(&app.by_id("stage.jam"));
    let badge = "stage.agent.Drummer.delivery";
    let draft = "Drums draft · 2 notes";
    app.until("the player previews the part before delivery", 10.0, |a| {
        let tree = a.tree();
        (tree.by_id(badge)?.name()? == "Chorus · draft"
            && tree.by_id("band.agent.Drummer.part")?.name()? == "Draft for Chorus"
            && tree.find(draft).is_some())
        .then_some(())
    });
    let project = || crate::producer::view(&app)["project"].clone();
    assert!(project()["scenes"][1]["clips"]["0"].is_null());
    app.shot("stage-draft");
    app.until("the delivered part replaces the draft", 10.0, |a| {
        let tree = a.tree();
        (tree.by_id(badge)?.name()? == "Chorus · ready"
            && tree.by_id("band.agent.Drummer.part")?.name()? == "Part ready for Chorus"
            && tree.find(draft).is_none())
        .then_some(())
    });
    assert!(project()["scenes"][1]["clips"]["0"].is_number());
    app.click(&app.by_id("stage.jam"));
}

#[test]
#[ignore = "the real Stage, private sound server and scripted band on Xvfb"]
fn ci_next_stage_room() {
    // Drop is the third scene. Keys receives a brief but supplies no part;
    // the other two players' next clips already exist when the band starts.
    let app = App::start(Opts {
        script: Some(json!({
            "producer": [{"calls":[["plan_section",{"scene":2,"briefs":[{"player":"Keys","task":"Write suspended chords."}]}]]},
                         {"text":"Drop is next."}],
            "player": vec![json!({"text":"Listening before I write."}); 12],
        })),
        ..Opts::default()
    });
    let panels: Vec<_> = ["browser", "band", "detail"]
        .map(|p| {
            let id = format!("layout.panel.{p}");
            let control = app.by_id(&id);
            (id, (control.toggled, control.disabled))
        })
        .into();
    app.click(&app.by_id("view.stage"));
    assert_eq!(app.by_id("stage.current").name(), Some("Jam off"));
    assert!(
        app.by_id("stage.performer")
            .name()
            .unwrap()
            .ends_with("No track armed")
    );
    app.until("Stage disables the three panel controls", 5.0, |a| {
        let t = a.tree();
        panels
            .iter()
            .all(|(id, _)| t.by_id(id).is_some_and(|node| node.disabled))
            .then_some(())
    });
    for (id, (before, _)) in &panels {
        let control = app.by_id(id);
        app.click(&control);
        assert_eq!(app.by_id(id).toggled, *before);
    }
    let names = ["Intro", "Build", "Drop", "Break", "Outro"];
    let scenes = command(
        &app,
        json!({"cmds":names.map(|name| json!({"cmd":"add_scene","name":name}))}),
    );
    assert_eq!(scenes["created"][2]["scene"], 2);
    command(&app, json!({"cmd":"set_tempo","bpm":124}));
    let tracks = [
        ("Kick", "Drummer", "Four on the floor", 0, vec![36; 8]),
        (
            "Hats",
            "Drummer",
            "Open hats",
            2,
            vec![42, 44, 42, 46, 42, 44, 42, 46],
        ),
        (
            "Bass",
            "Bassist",
            "Octave bounce",
            7,
            vec![41, 53, 48, 41, 44, 53, 48, 41],
        ),
        ("Chords", "Keys", "Suspended pads", 6, vec![53, 60, 65, 58]),
        ("Lead", "Keys", "Top line", 8, vec![65, 68, 72, 70, 68, 65]),
    ];
    let mut ids = Vec::new();
    for (name, owner, clip_name, color, pitches) in tracks {
        let track = command(&app, json!({"cmd":"add_track","name":name}))["created"][0]["track"]
            .as_u64()
            .unwrap();
        ids.push(track);
        let step = 3840 / pitches.len();
        let notes: Vec<_> = pitches
            .iter()
            .cycle()
            .take(pitches.len() * 4)
            .enumerate()
            .map(|(i, p)| json!({"start":i*step,"len":step*3/4,"pitch":p,"vel":74}))
            .collect();
        let made = command(
            &app,
            json!({"cmds":[{"cmd":"set_owner","track":track,"owner":owner},{"cmd":"set_track_color","track":track,"color":color},{"cmd":"set_instrument","track":track,"plugin":SINE},{"cmd":"add_clip","track":track,"bars":4,"name":clip_name,"notes":notes}]}),
        );
        let clip = made["created"][0]["clip"].as_u64().unwrap();
        command(
            &app,
            json!({"cmd":"set_scene_clip","scene":1,"track":track,"clip":clip}),
        );
        if owner != "Keys" {
            let prepared = command(
                &app,
                json!({
                    "cmd": "add_clip", "track": track, "name": format!("Drop preview {name}"),
                    "bars": 2, "notes": &notes[..2 * pitches.len()]
                }),
            );
            let drop_clip = prepared["created"][0]["clip"].as_u64().unwrap();
            command(
                &app,
                json!({"cmd":"set_scene_clip","scene":2,"track":track,"clip":drop_clip}),
            );
        }
    }
    let voice = command(&app, json!({"cmd":"add_track","name":"Voice"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    command(&app, json!({"cmd":"record","track":voice}));
    app.until("Stage shows the armed Voice track on the right", 5.0, |a| {
        let t = a.tree();
        let performer = t.by_id("stage.performer")?;
        (performer.name()?.ends_with("Voice armed")
            && performer.center()?.0 > t.by_id("stage.jam")?.center()?.0)
            .then_some(())
    });
    command(&app, json!({"cmd":"launch_scene","scene":1}));
    app.until(
        "all five instruments and player cards have reached the Stage",
        15.0,
        |a| {
            let t = a.tree();
            ids.iter()
                .all(|id| t.by_id(&format!("stage.track.{id}.level")).is_some())
                .then_some(())
        },
    );
    heat(&app, 20);
    app.click(&app.by_id("stage.jam"));
    app.until(
        "Build is playing, Drop is planned and the two prepared players and outstanding part agree",
        15.0,
        |a| {
            let t = a.tree();
            let ready = t.by_id("stage.current")?.name()? == "Build"
                && t.by_id("stage.next")?.name()? == "Drop"
                && t.by_id("stage.agent.Drummer.delivery")?.name()? == "Drop · ready"
                && t.by_id("stage.agent.Bassist.delivery")?.name()? == "Drop · ready"
                && t.by_id("stage.agent.Keys.delivery")?.name()? == "Drop · owes a part"
                && t.by_id("stage.countdown")?.name()?.contains("at bar");
            if !ready {
                return None;
            }
            for name in [
                "Drop preview Kick",
                "Drop preview Hats",
                "Drop preview Bass",
            ] {
                assert!(t.find(name).is_some(), "missing prepared clip {name}");
            }
            for name in ["Four on the floor", "Open hats", "Octave bounce"] {
                assert!(
                    t.find(name).is_none(),
                    "Stage still previews playing clip {name}"
                );
            }
            Some(())
        },
    );
    let landing = app
        .by_id("stage.agent.Drummer.landing")
        .name()
        .unwrap()
        .to_owned();
    let bar = landing.strip_prefix("Lands at bar ").unwrap();
    assert_eq!(
        app.by_id("stage.agent.Keys.landing").name(),
        Some(format!("Due by bar {bar}").as_str())
    );
    let tree = app.tree();
    assert!(
        tree.by_id("stage.progress")
            .unwrap()
            .name()
            .unwrap()
            .starts_with("bar ")
    );
    assert_eq!(
        tree.by_id("stage.tempo").unwrap().name(),
        Some("124.0 BPM   4/4")
    );
    for id in ids {
        assert_eq!(
            tree.by_id(&format!("stage.track.{id}.level")).unwrap().role,
            "Meter"
        );
    }
    for p in ["browser", "band", "detail"] {
        assert!(tree.by_id(&format!("panel.{p}.resize")).is_none());
    }
    // The temporary rail shows the players. Only Stage owns the jam controls.
    assert!(tree.by_id("band.agent.Drummer.name").is_some());
    assert!(tree.by_id("band.jam.hold").is_none());
    let extended = bar.parse::<u32>().unwrap() + 4;
    let expected = format!("Lands at bar {extended}");
    let owed = format!("Due by bar {extended}");
    app.click(&app.by_id("stage.jam.extend"));
    app.until(
        "Stage extends both the ready and the owed part by four bars",
        5.0,
        |a| {
            let t = a.tree();
            (t.by_id("stage.agent.Drummer.landing")?.name()? == expected
                && t.by_id("stage.agent.Keys.landing")?.name()? == owed)
                .then_some(())
        },
    );
    let before = app.by_id("stage.position").name().unwrap().to_owned();
    app.until("the Stage clock advances", 5.0, |a| {
        (a.tree().by_id("stage.position")?.name()? != before).then_some(())
    });
    heat(&app, 0);
    app.find("Heat at zero · section parked");
    app.shot("stage-cool");
    heat(&app, 90);
    app.until("the Stage resumes its countdown", 5.0, |a| {
        a.tree()
            .by_id("stage.countdown")?
            .name()?
            .contains("at bar")
            .then_some(())
    });
    app.shot("stage-warm");
    app.resize(800, 500);
    let hold = app.until("Stage controls fit at the minimum size", 5.0, |a| {
        let t = a.tree();
        let footer = t.by_id("stage.jam")?.bounds?[1];
        for id in [
            "stage.current",
            "stage.next",
            "stage.position",
            "stage.tempo",
            "stage.progress",
            "stage.countdown",
        ] {
            let bounds = t.by_id(id)?.bounds?;
            if !a.client_contains(bounds, t.pixels_per_point) || bounds[3] > footer {
                return None;
            }
        }
        for id in [
            "stage.focus",
            "stage.jam",
            "stage.jam.extend",
            "stage.jam.hold",
            "stage.heat",
            "stage.heat.value",
            "stage.performer",
        ] {
            if !a.client_contains(t.by_id(id)?.bounds?, t.pixels_per_point) {
                return None;
            }
        }
        let hold = t.by_id("stage.jam.hold")?;
        (!hold.disabled && hold.toggled == Some(false)).then(|| hold.clone())
    });
    app.shot("stage-minimum");
    app.click(&hold);
    let focus = app.until("Stage holds this section and disables Extend", 5.0, |a| {
        let t = a.tree();
        let focus = t.by_id("stage.focus")?;
        (t.by_id("stage.jam.hold")?.toggled == Some(true)
            && t.by_id("stage.jam.extend")?.disabled
            && t.by_id("stage.countdown")?.name()? == "Section held")
            .then(|| focus.clone())
    });
    app.click(&focus);
    let focus = app.until(
        "focused Stage keeps controls and hides both rails",
        5.0,
        |a| {
            let t = a.tree();
            let focus = t.by_id("stage.focus")?;
            (focus.toggled == Some(true)
                && t.by_id("browser.folded.search").is_none()
                && t.by_id("band.agent.Drummer.name").is_none()
                && t.by_id("stage.jam.hold")?.toggled == Some(true))
            .then(|| focus.clone())
        },
    );
    app.click(&focus);
    let release = app.until(
        "the temporary rails and Release hold return together",
        5.0,
        |a| {
            let t = a.tree();
            let release = t.by_id("stage.jam.hold")?;
            (t.by_id("stage.focus")?.toggled == Some(false)
                && t.by_id("browser.folded.search").is_some()
                && t.by_id("band.agent.Drummer.name").is_some()
                && release.toggled == Some(true))
            .then(|| release.clone())
        },
    );
    app.click(&release);
    app.until("Stage resumes the extended section", 5.0, |a| {
        let t = a.tree();
        (t.by_id("stage.jam.hold")?.toggled == Some(false)
            && t.by_id("stage.agent.Drummer.landing")?.name()? == expected)
            .then_some(())
    });
    app.resize(1600, 920);
    app.shot("stage-controls");
    app.click(&app.by_id("view.scenes"));
    // The bottom panel remeasures the expanded Jam card when the band rail
    // returns. Its first frame can place Hold below the visible rail.
    let hold = app.until("Hold is visible in the restored band rail", 5.0, |a| {
        let t = a.tree();
        let rail = t.by_id("panel.band.resize")?.bounds?;
        let hold = t.by_id("band.jam.hold")?;
        let bounds = hold.bounds?;
        (!hold.disabled && rail[1] <= bounds[1] && bounds[3] <= rail[3]).then(|| hold.clone())
    });
    app.click(&hold);
    app.until("the band holds the section", 5.0, |a| {
        (a.tree().by_id("band.jam.hold")?.toggled == Some(true)).then_some(())
    });
    app.click(&app.by_id("view.stage"));
    app.until("Stage drops the old deadline while held", 5.0, |a| {
        let t = a.tree();
        (t.by_id("stage.countdown")?.name()? == "Section held"
            && t.by_id("stage.agent.Keys.landing")?.name()? == "Section held"
            && t.by_id("stage.progress")?.name()?.starts_with("Held · bar"))
        .then_some(())
    });
    app.click(&app.by_id("stage.jam"));
    app.find("Jam off");
    command(
        &app,
        json!({"cmds":[{"cmd":"stop"},{"cmd":"set_song","slots":[{"scene":1,"bars":8}],"looped":true},
        {"cmd":"set_tempo_change","tick":3840,"bpm":96.0},{"cmd":"play_song"}]}),
    );
    app.until(
        "Stage and transport both show the audible second-bar tempo",
        10.0,
        |a| {
            let t = a.tree();
            (t.by_id("transport.tempo.source")?.name()? == "Song 96.0 BPM"
                && t.by_id("stage.tempo")?.name()? == "96.0 BPM   4/4")
                .then_some(())
        },
    );
    app.click(&app.by_id("view.scenes"));
    app.until("the previous panel arrangement returns", 5.0, |a| {
        let t = a.tree();
        (t.by_id("view.scenes")?.toggled == Some(true)
            && panels.iter().all(|(id, before)| {
                t.by_id(id)
                    .is_some_and(|n| (n.toggled, n.disabled) == *before)
            }))
        .then_some(())
    });
}
