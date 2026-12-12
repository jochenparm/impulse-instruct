//! Exercise the window's band rail with the scripted, unbilled Producer and player.
use serde_json::json;

use crate::{
    app::{App, Opts},
    producer::{submit, view},
};

#[test]
#[ignore = "opens a real window on the virtual display"]
fn ci_next_band_rail() {
    // IDs after the setup transaction: Drums 0, pulse 1, Verse 2 and Chorus 3.
    let script = json!({
        "producer": [
            {"calls":[["set_tempo",{"bpm":97}]]}, {"text":"I chose ninety-seven."},
            {"calls":[["plan_section",{"scene":3,"briefs":[{"player":"Drummer","task":"Write a backbeat."}]}]]},
            {"text":"The chorus is next."}
        ],
        "player": [
            {"calls":[["write_part",{"track":0,"name":"Backbeat","bars":1,
                "notes":[{"start":0,"len":480,"pitch":38}]}]]}, {"text":"Backbeat ready."}
        ]
    });
    let app = App::start(Opts {
        script: Some(script),
        ..Opts::default()
    });
    let click = |id: &str| app.click(&app.by_id(id));
    let text_is = |id: &str, text: &str| {
        app.until(&format!("{id} shows {text}"), 10.0, |a| {
            (a.tree().by_id(id)?.name()? == text).then_some(())
        })
    };
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Drums","role":"drums"},
            {"cmd":"add_clip","track":0,"name":"Pulse","bars":1,"launch":true},
            {"cmd":"add_scene","name":"Verse"},
            {"cmd":"set_scene_clip","scene":2,"track":0,"clip":1},
            {"cmd":"add_scene","name":"Chorus"}
        ]),
    );

    app.expand_rail("band");
    click("band.hire");
    click("band.hire.name");
    app.type_text("Drummer");
    click("band.hire.track.0");
    click("band.hire.style");
    app.type_text("dry backbeat");
    click("band.hire.submit");
    app.until("the track and playing style belong to Drummer", 5.0, |a| {
        let project = &view(a)["project"];
        (project["tracks"][0]["owner"] == "Drummer"
            && project["styles"]["Drummer"] == "dry backbeat")
            .then_some(())
    });
    text_is("band.agent.Drummer.track.0", "Drums");
    text_is("band.agent.Drummer.activity", "Idle");

    click("band.producer.settings");
    click("band.producer.brief.edit");
    click("band.producer.brief");
    app.type_text("Keep the chorus spare.");
    click("band.producer.brief.save");
    app.until("brief saved in the project", 5.0, |a| {
        (view(a)["project"]["brief"] == "Keep the chorus spare.").then_some(())
    });
    click("band.producer.voice");
    click("band.producer.voice.cedar");
    click("band.producer.speaks");
    app.until("speech enabled", 5.0, |a| {
        (a.tree().by_id("band.producer.speaks")?.toggled == Some(true)).then_some(())
    });
    click("band.producer.speaks");
    app.until("speech disabled", 5.0, |a| {
        (a.tree().by_id("band.producer.speaks")?.toggled == Some(false)).then_some(())
    });
    click("band.producer.settings");

    let original = view(&app)["project"]["tempo"]["bpm"].clone();
    click("ask.input");
    app.type_text("Choose a tempo for this arrangement");
    app.key("Return");
    app.until("Producer's tempo edit", 10.0, |a| {
        (view(a)["project"]["tempo"]["bpm"] == 97.0).then_some(())
    });
    text_is("band.agent.Producer.line", "I chose ninety-seven.");
    app.by_id("band.agent.Producer.change");
    click("band.agent.Producer.undo");
    app.until("the Producer card undid that tempo edit", 5.0, |a| {
        (view(a)["project"]["tempo"]["bpm"] == original).then_some(())
    });

    // A positive heat below the touch threshold lets the scripted player compose
    // its next part without scheduling an unrelated turn to alter this section.
    app.drag(&app.by_id("band.heat"), -40.0, 0.0);
    app.until("heat set between 1 and 30 percent", 5.0, |a| {
        let tree = a.tree();
        let percent = tree
            .by_id("band.heat.value")?
            .name()?
            .strip_suffix(" %")?
            .parse::<u32>()
            .ok()?;
        (1..=30).contains(&percent).then_some(())
    });
    text_is("band.jam.state", "Stopped");
    click("band.jam");
    text_is("band.jam.state", "Running");
    // The cards change height while the stand-in writes and publishes its part.
    // Wait for that real edit before aiming at the section controls below them.
    text_is("band.agent.Drummer.line", "Backbeat ready.");
    text_is("band.jam.current", "Verse");
    text_is("band.jam.next", "Chorus");
    text_is("band.jam.owed", "All parts ready");
    // The expanded Jam card measures its new height after publishing its first
    // controls. Aim at Extend once the whole button fits inside the band rail.
    let (extend, first) = app.until("Extend is visible for this section", 5.0, |a| {
        let tree = a.tree();
        let rail = tree.by_id("panel.band.resize")?.bounds?;
        let extend = tree.by_id("band.jam.extend")?;
        let bounds = extend.bounds?;
        let landing = tree
            .by_id("band.jam.landing")?
            .name()?
            .strip_prefix("At bar ")?
            .parse::<u32>()
            .ok()?;
        (!extend.disabled && rail[1] <= bounds[1] && bounds[3] <= rail[3])
            .then(|| (extend.clone(), landing))
    });
    app.click(&extend);
    text_is("band.jam.landing", &format!("At bar {}", first + 4));
    click("band.jam.hold");
    app.until("section held and extension disabled", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id("band.jam.hold")?.toggled == Some(true)
            && tree.by_id("band.jam.extend")?.disabled
            && tree.by_id("band.jam.landing")?.name()? == "Held")
            .then_some(())
    });
    app.shot("band-held");
    click("band.jam.hold");
    app.until("section released", 5.0, |a| {
        (a.tree().by_id("band.jam.hold")?.toggled == Some(false)).then_some(())
    });
    click("band.jam");
    text_is("band.jam.state", "Stopped");
    click("band.agent.Drummer.dismiss");
    app.until(
        "player returned the track and its style was removed",
        5.0,
        |a| {
            let state = view(a);
            (state["project"]["tracks"][0]["owner"].is_null()
                && state["project"]["styles"]["Drummer"].is_null()
                && a.tree().by_id("band.agent.Drummer.name").is_none())
            .then_some(())
        },
    );
    check_pinned_hold(&app, "band.agent.Player 0.name");
}

#[test]
#[ignore = "opens a real window on the virtual display"]
fn ci_next_band_rail_minimum() {
    let app = App::start(Opts::default());
    app.resize(800, 500);
    app.expand_rail("band");
    // The Producer card starts inside the shorter roster viewport.
    check_pinned_hold(&app, "band.agent.Producer.name");
}

fn check_pinned_hold(app: &App, roster_anchor: &str) {
    let mut owners = Vec::new();
    for index in 0..10 {
        let (status, made) = app.post(
            "/api/cmd",
            json!({"cmd":"add_track","name":format!("Part {index}")}),
        );
        assert_eq!(status, 200, "{made}");
        let id = made["created"][0]["track"].as_u64().unwrap();
        owners.push(json!({"cmd":"set_owner","track":id,"owner":format!("Player {index}")}));
    }
    submit(app, json!(owners));
    let (member, footer) = app.until("the band overflows above visible jam controls", 5.0, |a| {
        let t = a.tree();
        t.find("11 agents")?;
        let card = t.by_id(roster_anchor)?;
        let foot = t.by_id("band.jam.hold")?.bounds?;
        (card.bounds?[3] < foot[1] && a.client_contains(foot, t.pixels_per_point))
            .then(|| (card.clone(), foot))
    });
    let y = member.bounds.unwrap()[1];
    app.scroll_down(&member);
    app.until("scrolling players keeps the Jam card in place", 5.0, |a| {
        let t = a.tree();
        (t.by_id(roster_anchor)
            .and_then(|n| n.bounds)
            .is_none_or(|r| r[1] < y)
            && t.by_id("band.jam.hold")?.bounds? == footer
            && a.client_contains(footer, t.pixels_per_point))
        .then_some(())
    });
}
