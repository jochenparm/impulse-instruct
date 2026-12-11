use crate::{
    app::{App, Opts},
    window::command,
};
use serde_json::json;

#[test]
#[ignore = "drives the scene grid and mixer on a virtual display: scripts/acceptance.sh"]
fn ci_next_scenes() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let track = command(&app, json!({"cmd":"add_track","name":"Kick"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let clip = command(&app,json!({"cmd":"add_clip","track":track,"name":"Downbeat","bars":1,"notes":[{"start":0,"len":480,"pitch":36}]}))["created"][0]["clip"].as_u64().unwrap();
    let scene = command(&app, json!({"cmd":"add_scene","name":"Opening"}))["created"][0]["scene"]
        .as_u64()
        .unwrap();
    command(
        &app,
        json!({"cmd":"set_scene_clip","track":track,"clip":clip,"scene":scene}),
    );
    let cell = format!("scenes.cell.{scene}.{track}");
    app.click(&app.by_id(&format!("{cell}.select")));
    assert_eq!(app.get("/api/project").1["performance"]["playing"], false);
    app.click(&app.by_id(&format!("{cell}.launch")));
    app.until("clip launch starts playback", 5.0, |app| {
        let p = app.get("/api/project").1;
        (p["performance"]["active"][track.to_string()]["clip"] == clip
            && p["performance"]["playing"] == true)
            .then_some(())
    });
    app.shot("scenes-playing");
}
