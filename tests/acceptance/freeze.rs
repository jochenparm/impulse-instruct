//! Freezing a device from a live window and recovering its original sound.
use crate::{
    app::{App, Opts, SINE, Signal},
    producer::{project, submit},
    step02::{open_editor, until_running},
};
use serde_json::json;

#[test]
#[ignore = "freeze and bounce through the test plugin on a virtual display with private audio"]
fn ci_freeze_and_bounce() {
    let app = App::start(Opts {
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Voice"},
            {"cmd":"set_instrument","track":0,"plugin":SINE},
            {"cmd":"add_clip","track":0,"name":"Verse","bars":1,"notes":[{"start":0,"len":480,"pitch":64},{"start":960,"len":120,"pitch":60}]},
            {"cmd":"add_scene","name":"Build"},
            {"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"set_mix","track":0,"gain":0.5,"pan":0.25}
        ]),
    );
    let click = |id: &str| app.click(&app.by_id(id));
    let gain = |a: &App| a.get("/api/engine/params?track=0").1[0]["value"].as_f64();
    let hot = || {
        until_running(&app, "KM Test Sine");
        app.until("the original Quiet preset", 5., |a| {
            (gain(a) == Some(0.25)).then_some(())
        });
    };
    let frozen = || {
        app.until("the print, a stopped instrument and a waveform", 15., |a| {
            let p = project(a);
            let audio = &p["tracks"][0]["frozen"]["clips"]["1"];
            let tree = a.tree();
            tree.by_id("track.0.thaw")?;
            (audio["media"]["sha256"].is_string()
                && a.get("/api/engine").1["strips"].as_array()?.is_empty()
                && tree.by_id("scenes.cell.2.0.miniature")?.value.as_deref()
                    == Some("Audio waveform"))
            .then_some(())
        });
    };
    until_running(&app, "KM Test Sine");
    click("track.0.select");
    click("device.0.presets");
    click("device.0.preset.0");
    hot();
    open_editor(&app);
    click("track.0.menu");
    app.by_id("track.0.bounce");
    app.shot("freeze-menu");
    click("track.0.freeze");
    frozen();
    app.by_id("detail.frozen");
    assert!(app.by_id("detail.frozen.device.0").disabled);
    assert_eq!(
        project(&app)["tracks"][0]["clips"][0]["notes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    app.mixer();
    app.by_id("mixer.track.0.thaw");
    app.shot("frozen-track");
    click("mixer.track.0.mute");
    app.until("the frozen track is muted", 5., |a| {
        (project(a)["tracks"][0]["mix"]["mute"] == true).then_some(())
    });
    // The snowflake belongs to the exact track snapshot on screen.
    let frame = app.tree().frame;
    app.until("the unfreeze button on the muted track", 5., |a| {
        let tree = a.tree();
        tree.by_id("mixer.track.0.thaw")?;
        (tree.frame > frame).then_some(())
    });
    click("mixer.track.0.thaw");
    hot();
    app.by_id("scenes.cell.2.0.miniature");
    app.until("the note miniature after unfreeze", 5., |a| {
        (a.tree()
            .by_id("scenes.cell.2.0.miniature")?
            .value
            .as_deref()
            == Some("2 notes"))
        .then_some(())
    });
    app.right_click(&app.by_id("mixer.track.0.select"));
    click("mixer.track.0.freeze");
    frozen();
    app.stop(Signal::TERM);
    app.restart();
    frozen();
    app.resize(800, 500);
    app.by_id("track.0.thaw");
    app.shot("frozen-minimum");
    click("track.0.thaw");
    hot();
    app.fullscreen();
    click("track.0.menu");
    click("track.0.bounce");
    app.until(
        "one replacement clip without the original instrument",
        15.,
        |a| {
            let p = project(a);
            let t = &p["tracks"][0];
            (t["instrument"].is_null()
                && t["frozen"].is_null()
                && t["clips"][0]["audio"]["media"]["sha256"].is_string()
                && t["mix"]["gain"] == 0.5
                && t["mix"]["pan"] == 0.25
                && t["mix"]["mute"] == true
                && t["clips"][0]["id"] == 1
                && t["clips"].as_array()?.len() == 1)
                .then_some(())
        },
    );
    assert_eq!(app.post("/api/undo", json!({})).0, 200);
    hot();
    app.until("undo restores the notes", 5., |a| {
        (project(a)["tracks"][0]["clips"][0]["notes"]
            .as_array()?
            .len()
            == 2)
            .then_some(())
    });
}
