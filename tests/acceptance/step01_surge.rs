//! Step 1, locally: Surge XT plays A4 on the output in each of its formats.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::sound;
use crate::step02::track_with;

fn playing(app: &App) -> Option<bool> {
    app.get("/api/project").1["performance"]["playing"].as_bool()
}

/// Surge XT from `bundle` on a track, one bar of A4 launched and played.
fn surge_sounds(bundle: &str, shot: &str) {
    let home = std::env::var_os("HOME").expect("HOME");
    let surge = PathBuf::from(home).join(bundle);
    assert!(surge.exists(), "{} is missing", surge.display());
    let app = App::start(Opts {
        plugins: vec![surge],
        ..Opts::default()
    });
    track_with(&app, "Surge XT");
    let a4 = json!({"cmd": "add_clip", "track": 0, "bars": 1, "launch": true,
                    "notes": [{"start": 0, "len": 3840, "pitch": 69, "vel": 100}]});
    let (status, body) = app.post("/api/cmd", a4);
    assert_eq!(status, 200, "{body}");

    app.click(&app.find("PLAY"));
    app.until("the transport to play", 5.0, |a| {
        (playing(a) == Some(true)).then_some(())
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
    app.shot(shot);
    let samples = app.record_sink(1.0);
    let peak = sound::peak(&samples);
    assert!(peak > 0.01, "the output is silent (peak {peak})");
    let hz = sound::pitch_hz(&samples, sound::RATE).expect("a pitch on the output");
    assert!((hz - 440.0).abs() < 4.4, "A4 sounds at {hz} Hz");

    app.click(&app.find("STOP"));
    app.until("the transport to stop", 5.0, |a| {
        (playing(a) == Some(false)).then_some(())
    });
}

#[test]
#[ignore = "needs Surge XT in ~/.clap: scripts/acceptance.sh"]
fn local_01_surge_sound_clap() {
    surge_sounds(".clap/Surge XT.clap", "surge-clap-playing");
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3: scripts/acceptance.sh"]
fn local_01_surge_sound_vst3() {
    surge_sounds(".vst3/Surge XT.vst3", "surge-vst3-playing");
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2 and the helper built with LV2: scripts/acceptance.sh"]
fn local_01_surge_sound_lv2() {
    surge_sounds(".lv2/Surge XT.lv2", "surge-lv2-playing");
}
