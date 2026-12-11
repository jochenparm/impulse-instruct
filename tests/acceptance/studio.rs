//! Open each Studio page and operate a project route entirely with the real window.
use super::app::{App, Opts, SINE};
use serde_json::json;

#[test]
#[ignore = "drives Studio on a virtual display: scripts/acceptance.sh"]
fn ci_next_studio_routes_and_devices() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let (status, reply) = app.post("/api/cmd", json!({"cmd":"add_track","name":"Studio keys"}));
    assert_eq!(status, 200, "{reply}");
    let track = reply["created"][0]["track"].as_u64().unwrap();
    let (status, reply) = app.post(
        "/api/cmd",
        json!({
            "cmd":"set_instrument","track":track,"plugin":SINE
        }),
    );
    assert_eq!(status, 200, "{reply}");
    let (status, reply) = app.post("/api/cmd", json!({
        "cmd":"add_route","from":{"kind":"port","name":"Missing Studio keys"},"to":{"kind":"track","track":track}
    }));
    assert_eq!(status, 200, "{reply}");
    let route = app.get("/api/project").1["project"]["routes"][0]["id"]
        .as_u64()
        .unwrap();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.studio");
    click("monitor.pause");
    app.until("monitor paused", 5.0, |app| {
        (app.tree().by_id("monitor.pause")?.name()? == "Resume").then_some(())
    });
    click("monitor.capture");
    let captured = app.by_id("monitor.capture.path");
    assert!(captured.name().unwrap().ends_with(".jsonl"));
    click("monitor.capture");
    app.until("capture stopped", 5.0, |app| {
        app.tree()
            .by_id("monitor.capture.path")
            .is_none()
            .then_some(())
    });
    app.shot("studio-monitor");

    click("studio.routing");
    click("studio.track-output");
    click("studio.track-output.port");
    app.type_text("Studio offline destination");
    let channel = app.by_id("studio.track-output.channel");
    app.click(&channel);
    app.key("ctrl+a");
    app.type_text("7");
    app.key("Return");
    click("studio.track-output.apply");
    app.until("track output and channel saved", 5.0, |app| {
        let current = app.get("/api/project").1;
        let track = current["project"]["tracks"]
            .as_array()?
            .iter()
            .find(|t| t["id"] == track)?;
        (track["midi_out"] == json!({"port":"Studio offline destination","channel":6}))
            .then_some(())
    });
    click("studio.track-output.clear");
    app.until("track output disconnected", 5.0, |app| {
        let current = app.get("/api/project").1;
        let track = current["project"]["tracks"]
            .as_array()?
            .iter()
            .find(|t| t["id"] == track)?;
        track["midi_out"].is_null().then_some(())
    });
    click("studio.track-output");
    let switch = format!("route.{route}.enabled");
    click(&switch);
    app.until("project route disabled", 5.0, |app| {
        (app.get("/api/project").1["project"]["routes"][0]["enabled"] == false).then_some(())
    });
    click(&format!("route.{route}.rules"));
    let editor = format!("route.{route}.rules.json");
    click(&editor);
    app.key("ctrl+a");
    app.type_text(r#"[{"when":{"channels":[16]},"then":[]}]"#);
    click(&format!("route.{route}.rules.apply"));
    assert!(
        app.by_id(&format!("route.{route}.rules.error"))
            .name()
            .unwrap()
            .contains("channel")
    );
    assert_eq!(
        app.get("/api/project").1["project"]["routes"][0]["rules"],
        json!([])
    );
    app.shot("studio-routing");

    click("studio.devices");
    app.by_id("studio.clock.input");
    app.by_id("studio.clock.output");
    app.by_id("studio.profiles.reload");
    app.by_id("studio.learn.parameter");
    app.by_id("studio.learn.start");
    app.shot("studio-devices");

    click("engine.status");
    let playing = app.by_id("studio.audio.playing");
    assert!(playing.name().unwrap().contains("Hz"), "{playing:?}");
    app.until("outputs enumerated", 10.0, |app| {
        (!app.tree().by_id("studio.audio.output")?.disabled).then_some(())
    });
    // Select the very same private PulseAudio output the harness opened.
    let engine = app.get("/api/engine").1;
    let device = engine["audio"]["device"]["id"].as_str().unwrap();
    let output = format!("studio.audio.output.{device}");
    click(&output);
    app.until("named output selected instead of the default", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(&output)?.toggled == Some(true)
            && tree.by_id("studio.audio.output.default")?.toggled == Some(false))
        .then_some(())
    });
    click("studio.audio.apply");
    app.until("selected private audio output saved", 10.0, |app| {
        let bytes = std::fs::read(app.dir.join("data/settings.json")).ok()?;
        let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        (settings["audio_device"] == device).then_some(())
    });
    app.by_id("studio.audio.auto-frames");
    app.shot("studio-audio");
}
