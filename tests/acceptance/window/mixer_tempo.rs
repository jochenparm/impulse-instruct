use serde_json::{Value, json};

use super::command;
use crate::app::{App, Opts, SINE};
use std::path::PathBuf;

fn get(app: &App, path: &str) -> Value {
    let (status, body) = app.get(path);
    assert_eq!(status, 200, "{path}: {body}");
    body
}

fn click(app: &App, label: &str) {
    app.click(&app.find(label));
}

#[test]
#[ignore = "requires virtual display and private sound server"]
fn ci_11_tempo_change_and_drum_rows() {
    let app = App::start(Opts::default());
    let created = command(&app, json!({"cmd":"add_track","name":"Kit","role":"drums"}));
    let track = &created["created"][0]["track"];
    command(
        &app,
        json!({"cmd":"add_clip","track":track,"name":"Beat","bars":1,
        "notes":[{"start":0,"pitch":36,"len":240}]}),
    );

    // The timeline's draft starts at 120 BPM. Make the current song tempo different.
    command(&app, json!({"cmd":"set_tempo","bpm":100}));
    click(&app, "Timeline");
    click(&app, "Change tempo there");
    app.until("tempo changes at bar two", 5.0, |app| {
        let project = &get(app, "/api/project")["project"];
        (project["tempo"]["bpm"] == 100.0
            && project["tempo_changes"] == json!([{"tick":3840,"bpm":120.0}]))
        .then_some(())
    });
    app.find("bar 2: 120.0 BPM");

    click(&app, "Steps");
    app.right_click(&app.find("D2"));
    click(&app, "Use the General MIDI names");
    app.until("General MIDI map saved on the kit track", 5.0, |app| {
        let project = get(app, "/api/project");
        let drums = &project["project"]["tracks"][0]["drums"];
        drums
            .as_array()
            .is_some_and(|map| {
                map.len() == 47
                    && map.contains(&json!({"pitch":36,"name":"Bass Drum 1"}))
                    && map.contains(&json!({"pitch":38,"name":"Acoustic Snare"}))
            })
            .then_some(())
    });
    // These are the visible row labels after the naming menu has closed.
    app.find("Bass Drum 1");
    app.find("Acoustic Snare");
}

#[test]
#[ignore = "requires virtual display, private sound server and the test plugins"]
fn ci_07_mixer_routes_levels_and_insert() {
    mixer(Opts::default(), "KM Test Delay");
}

#[test]
#[ignore = "requires the Surge XT Effects CLAP plugin"]
fn local_07_mixer_with_surge_effects() {
    let mut opts = Opts::default();
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
    opts.plugins.push(home.join(".clap/Surge XT Effects.clap"));
    mixer(opts, "Surge XT Effects");
}

fn mixer(opts: Opts, effect: &str) {
    let app = App::start(opts);
    app.until("instrument and effect are available", 30.0, |app| {
        let plugins = get(app, "/api/plugins");
        let plugins = plugins.as_array().unwrap();
        (plugins.iter().any(|p| p["key"] == SINE)
            && plugins
                .iter()
                .any(|p| p["name"] == effect && p["format"] == "clap"))
        .then_some(())
    });
    let created = command(&app, json!({"cmd":"add_track","name":"Meter source"}));
    let track = &created["created"][0]["track"];
    command(
        &app,
        json!({"cmd":"set_instrument","track":track,"plugin":SINE}),
    );
    command(&app, json!({"cmd":"set_mix","track":track,"pan":-1}));
    command(
        &app,
        json!({"cmd":"add_clip","track":track,"launch":true,"bars":4,
        "notes":[{"start":0,"pitch":69,"len":15360,"vel":110}]}),
    );

    click(&app, "Mixer routing");
    click(&app, "+ Bus");
    app.click(&app.near("Bus 1", "SENDS"));
    app.click(&app.near("+ Effect", "+ Bus"));
    click(&app, effect);
    app.until(
        "the selected bus has its send and a running insert",
        20.0,
        |app| {
            let project = get(app, "/api/project");
            let project = &project["project"];
            let bus = &project["buses"][0];
            let insert = &bus["inserts"][0];
            (project["tracks"][0]["sends"][0]["bus"].as_u64().is_some()
                && project["tracks"][0]["sends"][0]["bus"] == bus["id"]
                && insert["id"].as_u64().is_some()
                && get(app, "/api/engine")["strips"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| {
                        s["slot"] == json!({"kind":"insert","insert":insert["id"]})
                            && s["plugin"] == insert["plugin"]
                            && s["state"] == "running"
                    }))
            .then_some(())
        },
    );
    // The effect picker and the installed insert both use the plugin name.
    // Wait for the picker to close and the mixer to lay out the insert's header.
    let mut previous = None;
    let header = app.until("the collapsed bus insert is ready to open", 10.0, |app| {
        let tree = app.tree();
        let buttons = tree.all(|node| node.role == "Button" && node.name() == Some(effect));
        let [header] = buttons.as_slice() else {
            return None;
        };
        let bounds = header.bounds?;
        let [_, top, right, bottom] = bounds;
        let bypass = tree.find("Bypass")?;
        let (x, y) = bypass.center()?;
        if header.toggled != Some(false) || right > x || !(top..=bottom).contains(&y) {
            return None;
        }
        let stable = previous
            .replace((tree.frame, bounds))
            .is_some_and(|(frame, rect)| frame < tree.frame && rect == bounds);
        stable.then(|| (*header).clone())
    });
    app.click(&header);
    let expanded = app.until("the bus insert shows its parameter sliders", 10.0, |app| {
        let tree = app.tree();
        let name = tree.find(effect)?;
        let (_, top) = name.center()?;
        let [left, bottom, right, _] = tree.near("+ Effect", "+ Bus")?.bounds?;
        let has_slider = tree.nodes.iter().any(|node| {
            node.role == "Slider"
                && node
                    .center()
                    .is_some_and(|(x, y)| (left..=right).contains(&x) && y > top && y < bottom)
        });
        (name.toggled == Some(true) && has_slider).then_some(tree.frame)
    });
    app.until("the expanded insert has painted", 5.0, |app| {
        (app.tree().frame > expanded).then_some(())
    });
    app.shot("bus-insert-controls");
    let project = get(&app, "/api/project");
    let bus = &project["project"]["buses"][0]["id"];
    // Give each signal a different level to detect a meter displaying the wrong strip.
    command(&app, json!({"cmd":"set_bus_mix","bus":bus,"gain":0.25}));
    let strips = [
        (json!({"kind":"track","track":track}), "Meter source"),
        (json!({"kind":"bus","bus":bus}), "Bus 1"),
        (json!({"kind":"master"}), "Master"),
    ];

    click(&app, "PLAY");
    app.until(
        "track, bus and master show the sounding strips",
        20.0,
        |app| meters_agree(app, &strips, live_levels_match).then_some(()),
    );
    let tree = app.tree();
    for prefix in [
        "Audio load ",
        "Late blocks ",
        "Helpers without RT ",
        "Limiter ",
    ] {
        assert!(
            tree.nodes
                .iter()
                .filter_map(|n| n.name())
                .any(|name| name.starts_with(prefix)),
            "missing engine readout: {prefix}"
        );
    }
    click(&app, "STOP");
    app.until("the stopped strips keep their held peaks", 10.0, |app| {
        meters_agree(app, &strips, held_peaks_match).then_some(())
    });
}

fn meters_agree(app: &App, strips: &[(Value, &str)], check: fn(&str, &Value) -> bool) -> bool {
    let meters = get(app, "/api/meters");
    let rows = meters["strips"].as_array().unwrap();
    let tree = app.tree();
    strips.iter().all(|(strip, name)| {
        let Some(row) = rows.iter().find(|row| row["strip"] == *strip) else {
            return false;
        };
        tree.nodes
            .iter()
            .filter(|n| n.role == "Meter")
            .filter_map(|n| n.name())
            .any(|label| {
                label
                    .split_once('\n')
                    .is_some_and(|(strip, readout)| strip == *name && check(readout, row))
            })
    })
}

fn live_levels_match(readout: &str, row: &Value) -> bool {
    if row["level"][0].as_f64().unwrap() < 0.001 {
        return false;
    }
    let mut lines = readout.lines();
    ["L", "R"].into_iter().enumerate().all(|(side, channel)| {
        let mut words = lines.next().unwrap_or_default().split_whitespace();
        if words.next() != Some(channel) {
            return false;
        }
        let text = words.next().unwrap_or_default();
        let db = match text {
            "−∞" => f64::NEG_INFINITY,
            n => n.parse::<f64>().unwrap_or(f64::NAN),
        };
        let api_db = 20.0 * row["level"][side].as_f64().unwrap().log10();
        // Window and API sample different audio blocks. A steady tone should agree
        // within 1 dB; the meter paints no level below its -60 dBFS floor.
        (db < -60.0 && api_db < -60.0) || (db - api_db).abs() <= 1.0
    })
}

fn held_peaks_match(readout: &str, row: &Value) -> bool {
    let mut lines = readout.lines();
    let held = &row["held"];
    // Wait for the live reading to decay by 12 dB while the peak stays high.
    row["level"][0].as_f64().unwrap() < held[0].as_f64().unwrap() / 4.0
        && [0, 1].into_iter().all(|side| {
            let gain = held[side].as_f64().unwrap() as f32;
            let db = if gain == 0.0 {
                "−∞".to_owned()
            } else {
                format!("{:.1}", 20.0 * gain.log10())
            };
            lines
                .next()
                .is_some_and(|line| line.ends_with(&format!("   held {db} dBFS")))
        })
}
