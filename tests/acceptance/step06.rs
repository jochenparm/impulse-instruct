//! Step 6: a player hired in the new window's band rail plays in the jam;
//! two sections switch, each on a bar line; dismissed, the player leaves
//! its track.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{BAR, billed, log_since, submit, view};

/// What the scenario makes: the drum track, its clip, and the scenes the
/// sections play.
const TRACK: u64 = 0;
const SCENE_B: u64 = 3;
const SCENE_C: u64 = 4;
const PLAYER: &str = "Drummer";
/// Each section's scene and the pitch of the one note the scripted player
/// writes for it.
const PARTS: [(u64, u64); 2] = [(SCENE_B, 36), (SCENE_C, 38)];

fn script() -> Value {
    let plan = |scene: u64, task: &str| {
        json!({ "calls": [["plan_section", {
            "scene": scene, "briefs": [{ "player": PLAYER, "task": task }],
        }]] })
    };
    let part = |name: &str, pitch: u64| {
        let note = json!({ "start": 0, "len": 480, "pitch": pitch });
        json!({ "calls": [["write_part", {
            "track": TRACK, "name": name, "bars": 1, "notes": [note],
        }]] })
    };
    let [(b, b_pitch), (c, c_pitch)] = PARTS;
    json!({
        "producer": [plan(b, "Half time."), { "text": "Next: B." },
                     plan(c, "Fills."), { "text": "Next: C." }],
        "player": [part("B part", b_pitch), { "text": "Done." },
                   part("C part", c_pitch), { "text": "Done." }],
    })
}

/// The section of `scene` plays what the scripted player wrote for it: the
/// clip in the scene's cell for its track holds exactly the one note at
/// `pitch`, and that clip is the one playing on the track.
fn plays_part(app: &App, (scene, pitch): (u64, u64)) {
    let now = view(app);
    let project = &now["project"];
    let cells = (project["scenes"].as_array().into_iter().flatten())
        .find(|s| s["id"] == scene)
        .map(|s| s["clips"].clone())
        .unwrap_or_else(|| panic!("no scene {scene}: {project:#}"));
    let cell = &cells[TRACK.to_string()];
    let clip = (project["tracks"][TRACK as usize]["clips"]
        .as_array()
        .into_iter()
        .flatten())
    .find(|c| c["id"] == *cell)
    .unwrap_or_else(|| panic!("scene {scene} has no clip of track {TRACK}: {cells}"));
    let notes: Vec<(u64, u64, u64)> = (clip["notes"].as_array().into_iter().flatten())
        .map(|n| {
            let field = |f: &str| n[f].as_u64().unwrap_or(u64::MAX);
            (field("start"), field("len"), field("pitch"))
        })
        .collect();
    assert_eq!(notes, [(0, 480, pitch)], "scene {scene}'s part: {clip:#}");
    let playing = &now["performance"]["active"][TRACK.to_string()]["clip"];
    assert_eq!(playing, cell, "scene {scene} switched to another clip");
}

/// The latest tick a clip was launched on, of those playing.
fn last_launch(app: &App) -> Option<u64> {
    let active = view(app)["performance"]["active"].clone();
    active
        .as_object()?
        .values()
        .filter_map(|a| a["launch"].as_u64())
        .max()
}

/// The scenario on any model; `secs` is how long both sections may take.
/// With `parts`, each section must play the part written for it.
fn jam(app: &App, secs: f64, parts: Option<[(u64, u64); 2]>) {
    let made = submit(
        app,
        json!([
            { "cmd": "set_tempo", "bpm": 240.0 },
            { "cmd": "add_track", "name": "Drums", "role": "drums" },
            { "cmd": "add_clip", "track": TRACK, "bars": 1, "launch": true },
            { "cmd": "add_scene", "name": "A" },
            { "cmd": "set_scene_clip", "scene": 2, "track": TRACK, "clip": 1 },
            { "cmd": "add_scene", "name": "B" },
            { "cmd": "add_scene", "name": "C" },
        ]),
    );
    let scenes: Vec<&Value> = made.iter().filter(|c| c.get("scene").is_some()).collect();
    assert_eq!(
        scenes,
        [
            &json!({ "scene": 2 }),
            &json!({ "scene": SCENE_B }),
            &json!({ "scene": SCENE_C })
        ]
    );

    // Hired in the band rail's form.
    app.expand_rail("band");
    app.click(&app.by_id("band.hire"));
    app.click(&app.by_id("band.hire.name"));
    app.type_text(PLAYER);
    app.click(&app.by_id(&format!("band.hire.track.{TRACK}")));
    app.click(&app.by_id("band.hire.submit"));
    app.until("the player to own the track", 5.0, |a| {
        (view(a)["project"]["tracks"][0]["owner"] == PLAYER).then_some(())
    });
    // At most 30 % heat nobody touches a playing section; above 0 the
    // player composes. The slider takes no typed value: drag it down from 50.
    app.drag(&app.by_id("band.heat"), -40.0, 0.0);
    app.until("heat between 1 and 30 percent", 5.0, |a| {
        let shown = a.tree().by_id("band.heat.value")?.name()?.to_owned();
        let percent: u32 = shown.strip_suffix(" %")?.parse().ok()?;
        (1..=30).contains(&percent).then_some(())
    });

    let since = view(app)["project"]["rev"].as_u64().expect("a revision");
    app.click(&app.by_id("band.jam"));
    app.until("the jam", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id("band.jam")?.toggled == Some(true)
            && tree.by_id("band.jam.state")?.name()? == "Running")
            .then_some(())
    });
    let switches = |a: &App| {
        log_since(a, since)
            .iter()
            .filter(|e| {
                e["label"]
                    .as_str()
                    .is_some_and(|l| l.starts_with("Producer: next section"))
            })
            .count()
    };
    let mut launched = Vec::new();
    for section in 1..=2 {
        app.until(&format!("section switch {section}"), secs, |a| {
            (switches(a) >= section).then_some(())
        });
        let tick = last_launch(app).expect("a clip plays");
        assert!(
            tick.is_multiple_of(BAR),
            "section {section} began at tick {tick}, not on a bar line"
        );
        launched.push(tick);
        if let Some(parts) = parts {
            plays_part(app, parts[section - 1]);
        }
    }
    assert!(launched[0] < launched[1], "{launched:?}");
    app.shot("jam");

    app.click(&app.by_id(&format!("band.agent.{PLAYER}.dismiss")));
    app.until("the track to be free", 5.0, |a| {
        view(a)["project"]["tracks"][0]["owner"]
            .is_null()
            .then_some(())
    });
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_06_jam() {
    let app = App::start(Opts {
        script: Some(script()),
        jam_min_section_seconds: Some(8),
        ..Opts::default()
    });
    // At 240 BPM, 32 bars of 1/4 last eight seconds and span eight whole 4/4 bars.
    submit(&app, json!([{ "cmd": "set_meter", "num": 1, "den": 4 }]));
    jam(&app, 20.0, Some(PARTS));
}

#[test]
#[ignore = "bills a jam of two sections: scripts/acceptance.sh --billed"]
fn billed_06_jam() {
    let app = App::start(billed(0.23));
    // A real band chooses its own scenes and notes.
    jam(&app, 300.0, None);
    // A jam names no model in the panel; what it spent shows it was real.
    let line = app
        .by_id("spend.session")
        .name()
        .unwrap_or_default()
        .to_owned();
    let spent = crate::report::spent_usd(&line).unwrap_or_default();
    assert!(spent > 0.0, "nothing was billed: {line:?}");
}
