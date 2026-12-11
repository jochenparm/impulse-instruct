//! Step 1, locally: Surge XT plays A4 on the output in each of its formats.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::sound;
use crate::step02::{add_track, load_instrument, surge};
use crate::tree::Node;

fn playing(app: &App) -> Option<bool> {
    app.get("/api/project").1["performance"]["playing"].as_bool()
}

/// One bar of A4 on the first track, launched.
pub fn a4_clip(app: &App) {
    let a4 = json!({"cmd": "add_clip", "track": 0, "bars": 1, "launch": true,
                    "notes": [{"start": 0, "len": 3840, "pitch": 69, "vel": 100}]});
    let (status, body) = app.post("/api/cmd", a4);
    assert_eq!(status, 200, "{body}");
}

/// The level of a steady sound: the middle of its 50 ms peaks. A note
/// that starts again within them, its old voice still sounding, lifts one
/// or two of them, not this.
fn level(samples: &[f32]) -> f32 {
    let mut peaks: Vec<f32> = samples
        .chunks(sound::RATE as usize / 20)
        .map(sound::peak)
        .collect();
    peaks.sort_by(f32::total_cmp);
    peaks[peaks.len() / 2]
}

/// PLAY, a second of the output, STOP: A4 is heard, at the level this
/// returns. The window as `shot` while it plays.
pub fn heard(app: &App, shot: &str) -> f32 {
    heard_with(app, shot, || app.find("PLAY"), || app.find("STOP"))
}

/// The controls belong to the scenario's window. Step 8 still runs classic.
fn heard_with(
    app: &App,
    shot: &str,
    play: impl FnOnce() -> Node,
    stop: impl FnOnce() -> Node,
) -> f32 {
    app.click(&play());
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

    app.click(&stop());
    app.until("the transport to stop", 5.0, |a| {
        (playing(a) == Some(false)).then_some(())
    });
    level(&samples)
}

/// Surge XT from `bundle` on a track, one bar of A4 launched and played.
fn surge_sounds(bundle: &str, shot: &str) {
    let app = App::start(Opts {
        ui: "next",
        plugins: vec![surge(bundle)],
        ..Opts::default()
    });
    add_track(&app);
    load_instrument(&app, "Surge XT");
    a4_clip(&app);
    heard_with(
        &app,
        shot,
        || app.by_id("transport.play"),
        || app.by_id("transport.stop"),
    );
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
