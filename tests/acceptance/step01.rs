//! Step 1: a track with the test instrument plays A4 on the output, and
//! comes back after an interrupted exit.

use serde_json::{Value, json};

use crate::app::{App, Opts, SINE, Signal};
use crate::{sound, step02};

fn playing(app: &App) -> Option<bool> {
    app.get("/api/project").1["performance"]["playing"].as_bool()
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_01_sound() {
    let app = App::start(Opts::default());
    step02::add_track(&app);
    let track = app.by_id("track.0.select");
    assert_eq!(track.name(), Some("Track 1"));
    app.right_click(&track);
    assert_eq!(app.by_id("track.0.remove").name(), Some("Remove track"));
    app.key("Escape");
    app.until("the track's menu to close", 5.0, |a| {
        a.tree().by_id("track.0.remove").is_none().then_some(())
    });

    step02::load_instrument(&app, "KM Test Sine");
    app.until("the test instrument to run", 30.0, |a| {
        let (_, engine) = a.get("/api/engine");
        engine["strips"]
            .as_array()?
            .iter()
            .any(|s| s["plugin"] == SINE && s["state"] == "running")
            .then_some(())
    });

    let a4 = json!({"cmd": "add_clip", "track": 0, "bars": 1, "launch": true,
                    "notes": [{"start": 0, "len": 3840, "pitch": 69, "vel": 100}]});
    let (status, body) = app.post("/api/cmd", a4);
    assert_eq!(status, 200, "{body}");

    app.click(&app.by_id("transport.play"));
    app.until("the transport to play", 5.0, |a| {
        (playing(a) == Some(true)).then_some(())
    });
    app.until("PLAY to show it", 5.0, |a| {
        a.tree()
            .by_id("transport.play")?
            .toggled
            .filter(|&on| on)
            .map(|_| ())
    });
    app.until("the meters to move", 10.0, |a| {
        let (_, meters) = a.get("/api/meters");
        let level = |s: &Value| s["level"][0].as_f64().unwrap_or(0.0);
        meters["strips"]
            .as_array()?
            .iter()
            .any(|s| level(s) > 0.0)
            .then_some(())
    });
    app.shot("playing");
    let samples = app.record_sink(1.0);
    let peak = sound::peak(&samples);
    assert!(peak > 0.01, "the output is silent (peak {peak})");
    let hz = sound::pitch_hz(&samples, sound::RATE).expect("a pitch on the output");
    assert!((hz - 440.0).abs() < 4.4, "A4 sounds at {hz} Hz");

    let tree = app.tree();
    let play = tree.by_id("transport.play").expect("visible Play");
    let stop = tree
        .control_right_of("transport.play")
        .expect("a control beside Play");
    assert_eq!(stop.id.as_deref(), Some("transport.stop"));
    assert_eq!(stop.name(), Some("Stop"));
    let (px, py) = play.center().unwrap();
    let (sx, sy) = stop.center().unwrap();
    assert!(sx > px && (sy - py).abs() < 1.0, "Stop is beside Play");
    app.click(stop);
    app.until("the transport to stop", 5.0, |a| {
        (playing(a) == Some(false)).then_some(())
    });

    // SIGINT writes the autosave; the next start opens it.
    let ended = app.stop(Signal::INT);
    assert_eq!(
        ended.code(),
        Some(130),
        "after SIGINT the app ended with {ended:?}"
    );
    app.restart();
    assert_eq!(app.by_id("track.0.select").name(), Some("Track 1"));
}
