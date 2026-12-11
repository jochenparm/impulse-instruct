//! Tab and menu screenshots with playable material in the editors.
use crate::app::App;
use serde_json::{Value, json};

mod menu_shots;
mod mixer_tempo;
mod parameter_menu;
mod roll_locks;

pub(super) fn command(app: &App, command: Value) -> Value {
    let (status, reply) = app.post("/api/cmd", command);
    assert_eq!(status, 200, "{reply}");
    reply
}

pub(super) fn screens(app: &App, instrument: &str) {
    let track = command(app, json!({"cmd":"add_track","name":"Lead"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let clip = command(
        app,
        json!({
            "cmd":"add_clip","track":track,"name":"Phrase","bars":1,
            "notes":[{"start":0,"len":480,"pitch":60},{"start":960,"len":480,"pitch":64}]
        }),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    let scene = command(app, json!({"cmd":"add_scene","name":"Verse"}))["created"][0]["scene"]
        .as_u64()
        .unwrap();
    command(
        app,
        json!({"cmd":"set_scene_clip","scene":scene,"track":track,"clip":clip}),
    );
    command(
        app,
        json!({"cmd":"place_clip","clip":clip,"start":0,"len":3840}),
    );
    command(
        app,
        json!({"cmd":"set_instrument","track":track,"plugin":instrument}),
    );

    command(
        app,
        json!({
            "cmd":"add_route","from":{"kind":"virtual","name":"Panel input"},
            "to":{"kind":"track","track":track}
        }),
    );

    let params = format!("/api/engine/params?track={track}");
    let param = app.until("instrument has an automatable parameter", 20.0, |app| {
        let (status, body) = app.get(&params);
        if status != 200 {
            return None;
        }
        serde_json::from_value::<Vec<km_ipc::wire::ParamInfo>>(body)
            .unwrap()
            .into_iter()
            .find(|p| p.automatable)
    });
    command(
        app,
        json!({"cmd":"set_automation","clip":clip,"target":{"id":param.id},
        "points":[{"tick":0,"value":param.min},{"tick":960,"value":param.max}]}),
    );

    for (i, (tab, content, slug)) in [
        ("Piano roll", "Grid", "piano-roll"),
        ("Steps", "C4 step 1", "steps"),
        ("Automation", "Point at 960", "automation"),
        ("Scenes & song", "+ Scene to chain", "scenes-song"),
        ("Timeline", "Change tempo there", "timeline"),
        ("MIDI monitor", "Panic", "midi-monitor"),
        ("Mixer routing", "+ Bus", "mixer-routing"),
        ("MIDI routing", "Project routes", "midi-routing"),
        ("Devices", "Reload profiles", "devices"),
    ]
    .into_iter()
    .enumerate()
    {
        app.click(&app.find(tab));
        app.until(&format!("{tab} is open"), 5.0, |app| {
            let tree = app.tree();
            tree.find(content)?;
            tree.find(tab)?.toggled.filter(|on| *on)
        });
        if tab == "Timeline" {
            app.find(&format!("Clip {clip} at 0"));
        }
        app.shot(&format!("tab-{i}-{slug}"));
        menu_shots::menus(app, tab, &param.name);
    }
}

/// Put a fixture clip in Scenes and return the ID of the cell that selects it.
pub(super) fn assign_scene_cell(app: &App, track: u64, clip: u64) -> String {
    let scene = command(app, json!({"cmd":"add_scene","name":"Verse"}))["created"][0]["scene"]
        .as_u64()
        .unwrap();
    command(
        app,
        json!({"cmd":"set_scene_clip","scene":scene,"track":track,"clip":clip}),
    );
    format!("scenes.cell.{scene}.{track}.select")
}
