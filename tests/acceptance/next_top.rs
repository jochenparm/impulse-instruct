//! The new window's top bar in a state like the mock-up's.
use serde_json::json;

use crate::app::{App, Opts};
use crate::window::command;

#[test]
#[ignore = "drives the next shell on a virtual display: scripts/acceptance.sh"]
fn ci_next_top_bar() {
    let app = App::start(Opts {
        ui: "next",
        script: Some(json!({ "producer": [
            { "calls": [["set_mix", { "track": 2, "gain": 0.7 }]] },
            { "text": "Darker bass." },
        ] })),
        ..Opts::default()
    });
    let names = ["Kick", "Hats", "Bass", "Chords", "Lead", "Voice"];
    let mut cmds: Vec<_> = names
        .iter()
        .map(|n| json!({"cmd": "add_track", "name": n}))
        .collect();
    cmds.extend(
        ["Intro", "Build", "Drop", "Break", "Outro"]
            .iter()
            .map(|n| json!({"cmd": "add_scene", "name": n})),
    );
    command(&app, json!({"label": "Set up the night", "cmds": cmds}));
    for (track, color) in [0, 2, 7, 6, 8, 10].into_iter().enumerate() {
        command(
            &app,
            json!({"cmd": "set_track_color", "track": track, "color": color}),
        );
    }
    command(&app, json!({"cmd": "set_tempo", "bpm": 124}));
    command(&app, json!({"cmd": "set_swing", "swing": 0.54}));
    app.key("ctrl+k");
    app.type_text("make the bass darker\n");
    app.until("the Producer's step and reply", 10.0, |app| {
        let tree = app.tree();
        let reply = tree.by_id("ask.status")?.name()? == "Darker bass.";
        let agent = tree.all(|n| {
            n.id.as_deref()
                .is_some_and(|i| i.starts_with("history.step."))
                && n.value.as_deref() == Some("agent step, current")
        });
        (reply && !agent.is_empty()).then_some(())
    });
    for id in [
        "spend.session",
        "spend.model",
        "log.open",
        "engine.status",
        "project.menu",
    ] {
        app.by_id(id);
    }
    let spent = app.by_id("spend.session");
    assert!(
        spent.name().unwrap().starts_with("Spent this session $"),
        "{spent:?}"
    );
    // A control reports its whole rectangle, also where the bar cuts it off.
    // The bar's frame (outer margin, hairline, inner margin: 10 points) lies
    // between its second row and the panels below, so a control that reaches
    // into it is cut. Each keeps the kit's button height (tokens::BUTTON_HEIGHT).
    let below = app.by_id("panel.browser.resize").bounds.unwrap()[1];
    for id in [
        "history.undo",
        "log.open",
        "layout.panel.band",
        "layout.panel.browser",
    ] {
        let [_, top, _, bottom] = app.by_id(id).bounds.unwrap();
        assert!(bottom - top >= 34.0, "{id} is {} tall", bottom - top);
        assert!(
            bottom <= below - 10.0 + 0.5,
            "{id} ends at {bottom}, into the bar's frame above {below}"
        );
    }
    app.fullscreen();
    app.shot("top-bar");
}
