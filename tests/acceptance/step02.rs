//! Step 2: a drag in a plugin's own window is one undo step, and Ctrl+Z
//! takes it back, in the project and in the plugin. In CI the test
//! instrument's editor, whose redone drag the project still has after the
//! app is asked to end and starts again; locally one Surge XT control in
//! each of its formats.

use std::path::PathBuf;

use serde_json::Value;

use crate::app::{App, Opts, PluginWindow, Signal};

/// Surge XT's editor at the size it was calibrated at, the same in all
/// three formats, and the Global Volume slider's handle in it.
pub const SURGE_SIZE: (u16, u16) = (1141, 711);
pub const GLOBAL_VOLUME: (i32, i32) = (1104, 50);
/// A point of Surge XT's panel left of that slider, and its colour there:
/// a tinted grey, which the app's own greys never are.
const SURGE_PANEL: ((i32, i32), [u8; 3]) = ((1000, 62), [205, 206, 212]);

/// The log's newest revision.
pub fn newest(app: &App) -> u64 {
    let (_, log) = app.get("/api/log");
    let revs = log.as_array().into_iter().flatten();
    revs.filter_map(|e| e["rev"].as_u64()).max().unwrap_or(0)
}

/// The labels of the log's entries after revision `rev`.
pub fn labels_since(app: &App, rev: u64) -> Vec<String> {
    let (_, log) = app.get(&format!("/api/log?since={rev}"));
    let entries = log.as_array().into_iter().flatten();
    entries
        .filter_map(|e| Some(e["label"].as_str()?.to_owned()))
        .collect()
}

/// "+ Track" in the window, with `instrument` chosen for it and running.
pub fn track_with(app: &App, instrument: &str) {
    app.click(&app.find("+ Track"));
    app.until("the window's new track", 10.0, |a| {
        let (_, view) = a.get("/api/project");
        (view["project"]["tracks"].as_array()?.len() == 1).then_some(())
    });
    app.click(&app.near("None", "INSTRUMENT"));
    app.click(&app.find(instrument));
    until_running(app, instrument);
}

pub fn add_track(app: &App) {
    app.click(&app.by_id("track.add"));
    app.until("the window's new track", 10.0, |a| {
        let (_, view) = a.get("/api/project");
        (view["project"]["tracks"].as_array()?.len() == 1).then_some(())
    });
}

/// Choose the registered instrument in the Browser and load it on track 0.
pub fn load_instrument(app: &App, instrument: &str) {
    let (status, plugins) = app.get("/api/plugins");
    assert_eq!(status, 200, "{plugins}");
    let mut keys = plugins
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["instrument"] == true && p["name"] == instrument)
        .map(|p| p["key"].as_str().unwrap());
    let key = keys
        .next()
        .unwrap_or_else(|| panic!("{instrument} is missing: {plugins}"));
    assert!(
        keys.next().is_none(),
        "multiple instruments named {instrument}"
    );
    app.click(&app.by_id("track.0.select"));
    app.click(&app.by_id(&format!("browser.instruments.{key}")));
    app.click(&app.by_id("browser.load"));
    until_running(app, instrument);
}

fn open_editor(app: &App) {
    let open = app.by_id("device.0.editor");
    assert_eq!(open.name(), Some("Open editor"));
    app.click(&open);
    app.until("the device to show Close editor", 10.0, |a| {
        (a.tree().by_id("device.0.editor")?.name()? == "Close editor").then_some(())
    });
}

/// Waits until a strip plays `instrument`.
pub fn until_running(app: &App, instrument: &str) {
    app.until(&format!("{instrument} to run"), 60.0, |a| {
        let (_, engine) = a.get("/api/engine");
        engine["strips"]
            .as_array()?
            .iter()
            .any(|s| s["name"] == instrument && s["state"] == "running")
            .then_some(())
    });
}

/// The first track's instrument parameter `name`: its id and value, live.
fn live(app: &App, name: &str) -> Option<(u64, f64)> {
    let (id, value, _) = live_and_assumed(app, name)?;
    Some((id, value))
}

/// Also whether that value is only the default the plugin declares.
pub fn live_and_assumed(app: &App, name: &str) -> Option<(u64, f64, bool)> {
    let (_, params) = app.get("/api/engine/params?track=0");
    let p = params.as_array()?.iter().find(|p| p["name"] == name)?;
    let assumed = p["assumed"].as_bool().unwrap_or(false);
    Some((p["id"].as_u64()?, p["value"].as_f64()?, assumed))
}

/// Whether two values of a parameter are the same, as plugins round them.
pub fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

/// The values the project holds for the first track's instrument.
pub fn held(app: &App) -> Value {
    let (_, view) = app.get("/api/project");
    view["project"]["tracks"][0]["instrument"]["params"].clone()
}

/// The drag in `win` from `from` by `by` moves parameter `name`: one log
/// entry; Ctrl+Z takes it back to where it was, in
/// the project and in the plugin, and Ctrl+Shift+Z brings the drag back.
/// A start the host only assumed (an LV2 property the plugin never
/// reported) is never written: undo then leaves the plugin as it is. Its
/// value before the drag, if known, and after.
fn one_undo_step(
    app: &App,
    win: &PluginWindow,
    from: (i32, i32),
    by: (i32, i32),
    name: &str,
) -> (Option<f64>, f64) {
    let (id, before, assumed) = app.until(&format!("the parameter {name:?}"), 10.0, |a| {
        live_and_assumed(a, name)
    });
    let rev = newest(app);

    app.drag_in(win, from, by);
    let label = format!("Set {name}");
    let labels = app.until(&format!("the log entry {label:?}"), 10.0, |a| {
        Some(labels_since(a, rev)).filter(|l| !l.is_empty())
    });
    assert_eq!(labels, [label.as_str()]);
    // Nothing else came of the drag meanwhile.
    assert_eq!(labels_since(app, rev), [label.as_str()]);
    let set = held(app);
    let value = set[id.to_string()]
        .as_f64()
        .expect("the dragged value in the project");
    assert_eq!(set.as_object().map(|p| p.len()), Some(1), "{set}");
    assert!(!same(value, before), "the drag moved nothing");
    app.until("the plugin to have the dragged value", 10.0, |a| {
        same(live(a, name)?.1, value).then_some(())
    });

    app.key("ctrl+z");
    let undo = format!("undo {label}");
    app.until("the drag undone", 10.0, |a| {
        (labels_since(a, rev) == [label.as_str(), undo.as_str()]).then_some(())
    });
    let key = id.to_string();
    if assumed {
        assert!(
            held(app)[&key].is_null(),
            "undo wrote a value: {}",
            held(app)
        );
        let (_, now) = live(app, name).expect("the parameter");
        assert!(same(now, value), "undo set {now}, the drag left {value}");
    } else {
        app.until("the drag undone in the project", 10.0, |a| {
            same(held(a)[&key].as_f64()?, before).then_some(())
        });
        app.until("the drag undone in the plugin", 10.0, |a| {
            same(live(a, name)?.1, before).then_some(())
        });
    }

    app.key("ctrl+shift+z");
    app.until("the drag redone", 10.0, |a| {
        same(held(a)[&key].as_f64()?, value).then_some(())
    });
    app.until("the drag redone in the plugin", 10.0, |a| {
        same(live(a, name)?.1, value).then_some(())
    });
    ((!assumed).then_some(before), value)
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_02_plugin_window() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    add_track(&app);
    load_instrument(&app, "KM Test Sine");
    open_editor(&app);
    let win = app.plugin_window("Track 1: KM Test Sine");
    assert_eq!(win.size, (256, 64));
    app.until_painted(&win, (0, 0), win.size);
    app.shot_of(&win, "editor");
    app.shot("editor-open");

    // Its width is a slider for gain: from x 4 to 192 of 256 is 0.75.
    let gain = one_undo_step(&app, &win, (4, 32), (188, 0), "gain");
    assert_eq!(gain, (Some(0.5), 0.75));
    // Redone, the editor shows gain 0.75 again: x 150 is on the bar.
    app.raise(&win);
    app.until_painted(&win, (0, 0), win.size);
    let (bar, rest) = (app.pixel_of(&win, (10, 32)), app.pixel_of(&win, (240, 32)));
    assert_ne!(bar, rest);
    app.until("the editor to show the redone gain", 10.0, |a| {
        (a.pixel_of(&win, (150, 32)) == bar).then_some(())
    });
    app.shot_of(&win, "editor-redone");

    // Nothing to save: asked to end, the app keeps the redone drag.
    assert_eq!(app.stop(Signal::TERM).code(), Some(143));
    app.restart();
    until_running(&app, "KM Test Sine");
    app.until("the redone gain after the restart", 30.0, |a| {
        let (id, now) = live(a, "gain")?;
        let kept = held(a)[id.to_string()].as_f64()?;
        (same(kept, 0.75) && same(now, 0.75)).then_some(())
    });
}

/// Surge XT's `bundle` under the home folder, which must have it.
pub fn surge(bundle: &str) -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME");
    let path = PathBuf::from(home).join(bundle);
    assert!(path.exists(), "{} is missing", path.display());
    path
}

/// Waits until Surge XT has drawn its window `win`, in front. A new window
/// can show what was under it before the plugin draws, and a press there
/// reaches nothing.
pub fn surge_drawn(app: &App, win: &PluginWindow) {
    let (at, colour) = SURGE_PANEL;
    app.raise(win);
    app.until("Surge XT to draw its window", 30.0, |a| {
        (a.pixel_of(win, at) == colour).then_some(())
    });
}

/// Surge XT in one format: its Global Volume slider dragged 60 pixels left.
fn surge_window(bundle: &str, shot: &str) {
    let app = App::start(Opts {
        ui: "next",
        plugins: vec![surge(bundle)],
        ..Opts::default()
    });
    add_track(&app);
    load_instrument(&app, "Surge XT");
    open_editor(&app);
    let win = app.plugin_window("Track 1: Surge XT");
    assert_eq!(
        win.size, SURGE_SIZE,
        "Surge XT's editor is not the size GLOBAL_VOLUME was calibrated at"
    );
    surge_drawn(&app, &win);
    app.shot_of(&win, shot);
    let (before, after) = one_undo_step(&app, &win, GLOBAL_VOLUME, (-60, 0), "Global Volume");
    if let Some(before) = before {
        assert!(
            after < before,
            "dragged left, Global Volume went from {before} to {after}"
        );
    }
    app.shot_of(&win, &format!("{shot}-dragged"));
}

#[test]
#[ignore = "needs Surge XT in ~/.clap: scripts/acceptance.sh"]
fn local_02_surge_window_clap() {
    surge_window(".clap/Surge XT.clap", "surge-clap");
}

#[test]
#[ignore = "needs Surge XT in ~/.vst3: scripts/acceptance.sh"]
fn local_02_surge_window_vst3() {
    surge_window(".vst3/Surge XT.vst3", "surge-vst3");
}

#[test]
#[ignore = "needs Surge XT in ~/.lv2 and the helper built with LV2: scripts/acceptance.sh"]
fn local_02_surge_window_lv2() {
    surge_window(".lv2/Surge XT.lv2", "surge-lv2");
}
