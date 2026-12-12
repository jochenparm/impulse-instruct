//! Step 8, locally: Surge XT as its own window left it comes back with the
//! project, in each of its formats. Saved by name, it comes back after New
//! and Open; changed again and not saved, it comes back from the autosave
//! after an interrupt and a restart, still unsaved.

use serde_json::json;

use crate::app::{App, Opts, PluginWindow, Signal};
use crate::step01_surge::{a4_clip, heard};
use crate::step02::{
    GLOBAL_VOLUME, SURGE_SIZE, held, labels_since, live_and_assumed, newest, same, surge,
    surge_drawn, track_with, unsaved, until_running,
};

const VOLUME: &str = "Global Volume";
/// How far left each change drags the Global Volume slider.
const DRAG: (i32, i32) = (-100, 0);

/// Surge XT's own window for the first track, open and painted.
fn editor(app: &App) -> PluginWindow {
    app.click(&app.find("Open editor"));
    app.find("Close editor");
    let win = app.plugin_window("Track 1: Surge XT");
    assert_eq!(
        win.size, SURGE_SIZE,
        "Surge XT's editor is not the size GLOBAL_VOLUME was calibrated at"
    );
    surge_drawn(app, &win);
    win
}

/// Global Volume turned down in Surge XT's window: one log entry, the
/// project unsaved, the plugin and the project agreeing on the value.
/// Its id and that value.
fn turn_down(app: &App, win: &PluginWindow, shot: &str) -> (u64, f64) {
    let rev = newest(app);
    app.drag_in(win, GLOBAL_VOLUME, DRAG);
    let label = format!("Set {VOLUME}");
    app.until(&format!("the log entry {label:?}"), 10.0, |a| {
        (labels_since(a, rev) == [label.as_str()]).then_some(())
    });
    app.until("the project unsaved", 10.0, |a| {
        (unsaved(a) == Some(true)).then_some(())
    });
    let (id, _, _) = live_and_assumed(app, VOLUME).expect(VOLUME);
    let value = held(app)[id.to_string()]
        .as_f64()
        .expect("the dragged value in the project");
    app.until("the plugin to have the dragged value", 10.0, |a| {
        let (_, now, assumed) = live_and_assumed(a, VOLUME)?;
        (same(now, value) && !assumed).then_some(())
    });
    app.shot_of(win, shot);
    (id, value)
}

/// The project came back: Surge XT runs with Global Volume at `value`,
/// known, in the plugin and in the project, and sounds at the `level` it
/// had then; the project is unsaved or not as `unsaved_now` says.
fn restored(app: &App, (id, value): (u64, f64), level: f32, unsaved_now: bool, shot: &str) {
    until_running(app, "Surge XT");
    app.until(&format!("{VOLUME} back in the plugin"), 30.0, |a| {
        let (now_id, now, assumed) = live_and_assumed(a, VOLUME)?;
        (now_id == id && same(now, value) && !assumed).then_some(())
    });
    let project = held(app);
    let kept = project[id.to_string()].as_f64();
    assert!(
        kept.is_some_and(|kept| same(kept, value)),
        "{VOLUME} {value} is not in the project: {project}"
    );
    // The window's first frame with another project drops the input that
    // came with it, so it shows this one before anything is clicked.
    app.shot(&format!("{shot}-back"));
    let back = heard(app, shot);
    assert!(
        (back / level - 1.0).abs() < 0.1,
        "Surge XT played at level {level}, and at {back} when it came back"
    );
    assert_eq!(
        unsaved(app),
        Some(unsaved_now),
        "the project's unsaved mark after it came back"
    );
}

/// Surge XT from `bundle`: changed in its window, saved, replaced by a new
/// project and opened; then changed again, interrupted and restarted.
fn surge_state(bundle: &str, shot: &str) {
    let app = App::start(Opts {
        ui: "classic",
        plugins: vec![surge(bundle)],
        ..Opts::default()
    });
    track_with(&app, "Surge XT");
    a4_clip(&app);
    let full = heard(&app, &format!("{shot}-full"));
    let win = editor(&app);
    let saved = turn_down(&app, &win, &format!("{shot}-saved"));
    let level = heard(&app, &format!("{shot}-saved-playing"));
    assert!(
        level < full * 0.8,
        "{VOLUME} turned down, yet the level went from {full} to {level}"
    );

    let (status, body) = app.post("/api/projects/save", json!({"name": "surge"}));
    assert_eq!(status, 200, "{body}");
    app.until("the project saved", 10.0, |a| {
        (unsaved(a) == Some(false)).then_some(())
    });
    let (status, body) = app.post("/api/projects/new", json!({}));
    assert_eq!(status, 200, "{body}");
    app.until("a new project without Surge XT", 30.0, |a| {
        let (_, view) = a.get("/api/project");
        let (_, engine) = a.get("/api/engine");
        let surge = |s: &serde_json::Value| s["name"] == "Surge XT";
        (view["project"]["tracks"].as_array()?.is_empty()
            && !engine["strips"].as_array()?.iter().any(surge))
        .then_some(())
    });
    let (status, body) = app.post("/api/projects/open", json!({"name": "surge"}));
    assert_eq!(status, 200, "{body}");
    restored(&app, saved, level, false, &format!("{shot}-opened"));

    // Turned down again and not saved: the autosave that SIGINT writes has
    // the change, and the restarted app still calls it unsaved.
    let win = editor(&app);
    let changed = turn_down(&app, &win, &format!("{shot}-changed"));
    assert!(
        changed.1 < saved.1,
        "dragged left, {VOLUME} went from {} to {}",
        saved.1,
        changed.1
    );
    let quieter = heard(&app, &format!("{shot}-changed-playing"));
    assert!(
        quieter < level * 0.8,
        "{VOLUME} turned down again, yet the level went from {level} to {quieter}"
    );
    let ended = app.stop(Signal::INT);
    assert_eq!(
        ended.code(),
        Some(130),
        "after SIGINT the app ended with {ended:?}"
    );
    app.restart();
    restored(&app, changed, quieter, true, &format!("{shot}-restarted"));
}

#[test]
#[ignore = "needs Surge XT in ~/.clap: scripts/acceptance.sh"]
fn local_08_surge_state_clap() {
    surge_state(".clap/Surge XT.clap", "surge-clap");
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3: scripts/acceptance.sh"]
fn local_08_surge_state_vst3() {
    surge_state(".vst3/Surge XT.vst3", "surge-vst3");
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2 and the helper built with LV2: scripts/acceptance.sh"]
fn local_08_surge_state_lv2() {
    surge_state(".lv2/Surge XT.lv2", "surge-lv2");
}
