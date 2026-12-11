//! Step 6: a player hired in the window plays in the jam; two sections
//! switch, each on a bar line; dismissed, the player leaves its track.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{BAR, billed, log_since, submit, view};

/// What the scenario makes: the drum track, its clip, and the scenes the
/// sections play.
const TRACK: u64 = 0;
const SCENE_B: u64 = 3;
const SCENE_C: u64 = 4;
const PLAYER: &str = "Drummer";

fn script() -> Value {
    let plan = |scene: u64, task: &str| {
        json!({ "calls": [["plan_section", {
            "scene": scene, "briefs": [{ "player": PLAYER, "task": task }],
        }]] })
    };
    let part = |name: &str, pitch: u8| {
        let note = json!({ "start": 0, "len": 480, "pitch": pitch });
        json!({ "calls": [["write_part", {
            "track": TRACK, "name": name, "bars": 1, "notes": [note],
        }]] })
    };
    json!({
        "producer": [plan(SCENE_B, "Half time."), { "text": "Next: B." },
                     plan(SCENE_C, "Fills."), { "text": "Next: C." }],
        "player": [part("B part", 36), { "text": "Done." },
                   part("C part", 38), { "text": "Done." }],
    })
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
fn jam(app: &App, secs: f64) {
    // Fast, so that a section lasts its shortest, half a minute.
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

    // Hired in the window's form.
    app.click(&app.find("Hire a player"));
    let name = app.until("the hiring form's name field", 5.0, |a| {
        let tree = a.tree();
        let form = tree
            .nodes
            .iter()
            .position(|n| n.name() == Some("Hire a player"))?;
        tree.nodes[form..]
            .iter()
            .find(|n| n.role == "TextInput")
            .cloned()
    });
    app.click(&name);
    app.type_text(PLAYER);
    app.click(&app.near("Drums", "Hire"));
    app.click(&app.find("Hire"));
    app.until("the player to own the track", 5.0, |a| {
        (view(a)["project"]["tracks"][0]["owner"] == PLAYER).then_some(())
    });
    // At most 30 % heat nobody touches a playing section.
    app.click(&app.find("50%"));
    app.key("ctrl+a");
    app.type_text("25\n");
    app.find("25%");

    let since = view(app)["project"]["rev"].as_u64().expect("a revision");
    app.click(&app.find("JAM"));
    app.until("the jam", 5.0, |a| {
        a.tree().find("JAM")?.toggled.filter(|&on| on).map(|_| ())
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
    }
    assert!(launched[0] < launched[1], "{launched:?}");
    app.shot("jam");

    app.click(&app.find("Dismiss"));
    app.until("the track to be free", 5.0, |a| {
        view(a)["project"]["tracks"][0]["owner"]
            .is_null()
            .then_some(())
    });
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_06_jam() {
    let app = App::start(Opts {
        script: Some(script()),
        ..Opts::default()
    });
    jam(&app, 90.0);
}

#[test]
#[ignore = "bills a jam of two sections: scripts/acceptance.sh --billed"]
fn billed_06_jam() {
    let app = App::start(billed(0.23));
    jam(&app, 300.0);
    // A jam names no model in the panel; what it spent shows it was real.
    let line = app.spend_line().unwrap_or_default();
    let spent = crate::report::spent_usd(&line).unwrap_or_default();
    assert!(spent > 0.0, "nothing was billed: {line:?}");
}
