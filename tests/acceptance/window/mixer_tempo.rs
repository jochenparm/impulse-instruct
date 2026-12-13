use serde_json::{Value, json};

use super::{assign_scene_cell, command};
use crate::app::{App, Opts, SINE};
use std::path::PathBuf;

fn get(app: &App, path: &str) -> Value {
    let (status, body) = app.get(path);
    assert_eq!(status, 200, "{path}: {body}");
    body
}

#[test]
#[ignore = "requires virtual display and private sound server"]
fn ci_11_tempo_change_and_drum_rows() {
    let app = App::start(Opts::default());
    let created = command(&app, json!({"cmd":"add_track","name":"Kit","role":"drums"}));
    let track = created["created"][0]["track"].as_u64().unwrap();
    let created = command(
        &app,
        json!({"cmd":"add_clip","track":track,"name":"Beat","bars":1,
        "notes":[{"start":0,"pitch":36,"len":240}]}),
    );
    let clip = created["created"][0]["clip"].as_u64().unwrap();
    let cell = assign_scene_cell(&app, track, clip);
    command(&app, json!({"cmd":"set_tempo","bpm":100}));
    app.click(&app.by_id("view.timeline"));
    app.click(&app.by_id("timeline.arrange"));
    app.click(&app.by_id("timeline.tempo"));
    app.click(&app.by_id("timeline.tempo.bpm"));
    app.key("ctrl+a");
    app.type_text("120");
    app.key("Return");
    app.click(&app.by_id("timeline.tempo.set"));
    app.until("tempo changes at bar two", 5.0, |app| {
        let project = &get(app, "/api/project")["project"];
        (project["tempo"]["bpm"] == 100.0
            && project["tempo_changes"] == json!([{"tick":3840,"bpm":120.0}]))
        .then_some(())
    });
    let marker = app.by_id("timeline.tempo.marker.3840");
    assert_eq!(marker.name(), Some("120.0 BPM"));
    app.shot("timeline-bar-two-tempo");
    app.click(&app.by_id("view.scenes"));
    app.click(&app.by_id(&cell));
    app.click(&app.by_id(&format!("clip.{clip}.steps")));
    let row = |pitch| format!("track.{track}.drum.{pitch}.row");
    app.right_click(&app.by_id(&row(38)));
    app.click(&app.by_id(&format!("track.{track}.drums.gm")));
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
    app.until(
        "the named rows are visible with their menu dismissed",
        5.0,
        |a| {
            let tree = a.tree();
            (tree.by_id(&format!("track.{track}.drums.gm")).is_none()
                && tree.by_id(&row(36))?.name() == Some("Bass Drum 1")
                && tree.by_id(&row(38))?.name() == Some("Acoustic Snare"))
            .then_some(())
        },
    );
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
    let effect_key = app.until("instrument and effect are available", 30.0, |app| {
        let plugins = get(app, "/api/plugins");
        let plugins = plugins.as_array()?;
        if !plugins.iter().any(|p| p["key"] == SINE) {
            return None;
        }
        let plugin = plugins
            .iter()
            .find(|p| p["name"] == effect && p["format"] == "clap")?;
        plugin["key"].as_str().map(str::to_owned)
    });
    let created = command(&app, json!({"cmd":"add_track","name":"Meter source"}));
    let track = created["created"][0]["track"].as_u64().unwrap();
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

    let click = |id: &str| app.click(&app.by_id(id));
    click("view.studio");
    click("studio.mixer");
    click("mixer.bus.add");
    let bus = app.until("the mixer adds Bus 1", 5.0, |a| {
        let project = get(a, "/api/project");
        let bus = &project["project"]["buses"][0];
        (bus["name"] == "Bus 1")
            .then(|| bus["id"].as_u64())
            .flatten()
    });
    let bus_pan = |a: &App| get(a, "/api/project")["project"]["buses"][0]["mix"]["pan"].as_f64();
    assert_eq!(bus_pan(&app), Some(0.0));
    let mut pan = app.by_id(&format!("mixer.bus.{bus}.pan"));
    let [left, top, right, bottom] = pan.bounds.unwrap();
    let width = right - left;
    app.drag(&pan, width * 0.25, 0.0);
    let dragged = app.until("the bus pans right", 5.0, |a| {
        bus_pan(a).filter(|v| *v > 0.25)
    });
    // Reset from the opposite side. Undo must go back to the drag's value.
    let x = left + width * 0.25;
    pan.bounds = Some([x, top, x, bottom]);
    app.double_click(&pan);
    app.until("double-click restores the bus pan to center", 5.0, |a| {
        (bus_pan(a)? == 0.0).then_some(())
    });
    app.key("ctrl+z");
    app.until("one undo restores the dragged bus pan", 5.0, |a| {
        (bus_pan(a)? == dragged).then_some(())
    });
    app.key("ctrl+shift+z");
    app.until("redo centers the bus pan", 5.0, |a| {
        (bus_pan(a)? == 0.0).then_some(())
    });
    click(&format!("mixer.track.{track}.send.{bus}"));
    click(&format!("mixer.bus.{bus}.insert.add"));
    let entry = format!("mixer.bus.{bus}.effect.{effect_key}");
    click(&entry);
    let insert = app.until(
        "the selected bus has its send and a running insert",
        20.0,
        |app| {
            let project = get(app, "/api/project");
            let project = &project["project"];
            let insert = &project["buses"][0]["inserts"][0];
            let id = insert["id"].as_u64()?;
            (project["tracks"][0]["sends"][0]["bus"] == bus
                && insert["plugin"] == effect_key
                && get(app, "/api/engine")["strips"]
                    .as_array()?
                    .iter()
                    .any(|s| {
                        s["slot"] == json!({"kind":"insert","insert":id})
                            && s["plugin"] == effect_key
                            && s["state"] == "running"
                    }))
            .then_some(id)
        },
    );
    let expand_id = format!("mixer.insert.{insert}.expand");
    let mut previous = None;
    let header = app.until("the collapsed bus insert is ready to open", 10.0, |a| {
        let tree = a.tree();
        let header = tree.by_id(&expand_id)?;
        let bounds = header.bounds?;
        let [_, top, right, bottom] = bounds;
        let (x, y) = tree
            .by_id(&format!("mixer.insert.{insert}.bypass"))?
            .center()?;
        if tree.by_id(&entry).is_some()
            || header.toggled != Some(false)
            || header.name() != Some(effect)
            || right > x
            || !(top..=bottom).contains(&y)
        {
            previous = None;
            return None;
        }
        let stable = previous
            .replace((tree.frame, bounds))
            .is_some_and(|(frame, rect)| frame < tree.frame && rect == bounds);
        stable.then(|| header.clone())
    });
    app.click(&header);
    let params = format!("mixer.insert.{insert}.param.");
    let expanded = app.until("the bus insert shows its parameter sliders", 10.0, |a| {
        let tree = a.tree();
        (tree.by_id(&expand_id)?.toggled == Some(true)
            && tree.nodes.iter().any(|n| {
                n.role == "Slider"
                    && !n.disabled
                    && n.bounds.is_some()
                    && n.id.as_ref().is_some_and(|id| id.starts_with(&params))
            }))
        .then_some(tree.frame)
    });
    app.until("the expanded insert has painted", 5.0, |app| {
        (app.tree().frame > expanded).then_some(())
    });
    app.shot("bus-insert-controls");
    // Give each signal a different level to detect a meter displaying the wrong strip.
    command(&app, json!({"cmd":"set_bus_mix","bus":bus,"gain":0.25}));
    let strips = [
        (
            json!({"kind":"track","track":track}),
            format!("mixer.track.{track}.level"),
            "Meter source",
        ),
        (
            json!({"kind":"bus","bus":bus}),
            format!("mixer.bus.{bus}.level"),
            "Bus 1",
        ),
        (
            json!({"kind":"master"}),
            "mixer.master.level".into(),
            "Master",
        ),
    ];
    click("transport.play");
    app.until(
        "track, bus and master show the sounding strips",
        20.0,
        |app| meters_agree(app, &strips, live_levels_match).then_some(()),
    );
    let tree = app.tree();
    for (id, prefix) in [
        ("mixer.engine.load", "Audio load "),
        ("mixer.engine.late", "Late blocks "),
        ("mixer.engine.non-rt-helpers", "Helpers without RT "),
        ("mixer.engine.limiter", "Limiter "),
    ] {
        assert!(
            tree.by_id(id)
                .and_then(|n| n.name())
                .is_some_and(|name| name.starts_with(prefix)),
            "missing engine readout: {prefix}"
        );
    }
    // Keep the hard-left live check above, then give both sides a peak to clear.
    command(&app, json!({"cmd":"set_mix","track":track,"pan":-0.5}));
    app.until("each strip has two audible channels", 10.0, |a| {
        meters_agree(a, &strips, |readout, row| {
            row["level"][1].as_f64().unwrap() > 0.001 && live_levels_match(readout, row)
        })
        .then_some(())
    });
    click("transport.stop");
    app.until("the stopped strips keep their held peaks", 10.0, |app| {
        meters_agree(app, &strips, held_peaks_match).then_some(())
    });
    click("view.scenes");
    app.by_id("scenes.quantize");
    app.mixer();
    app.until("the same held peaks in the mixer panel", 5.0, |app| {
        meters_agree(app, &strips, held_peaks_match).then_some(())
    });
    let before = get(&app, "/api/meters");
    let original = |row: &Value| {
        &before["strips"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["strip"] == row["strip"])
            .unwrap()["held"]
    };
    let preserved = || {
        meters_agree(&app, &strips, |readout, row| {
            &row["held"] == original(row) && held_readout_matches(readout, row)
        })
    };
    let open_master = || {
        assert!(app.tree().by_id("mixer.peaks.reset").is_none());
        click("mixer.master.name");
        let mut previous = None;
        app.until("the Master menu has settled", 5.0, |a| {
            let tree = a.tree();
            let reset = tree.by_id("mixer.peaks.reset")?;
            let bounds = reset.bounds?;
            let stable = previous
                .replace((tree.frame, bounds))
                .is_some_and(|(frame, rect)| frame < tree.frame && rect == bounds);
            (stable && !reset.disabled).then_some(())
        });
        assert!(preserved(), "opening Master must preserve the peaks");
    };
    open_master();
    app.key("Escape");
    app.until("Escape dismisses Master", 5.0, |a| {
        a.tree().by_id("mixer.peaks.reset").is_none().then_some(())
    });
    assert!(preserved(), "dismissing Master must preserve the peaks");
    open_master();
    app.shot("master-peaks-menu");
    click("mixer.peaks.reset");
    app.until("one reset clears held peaks on every strip", 5.0, |a| {
        let reset = meters_agree(a, &strips, |readout, row| {
            let old = original(row);
            [0, 1]
                .into_iter()
                .all(|side| row["held"][side].as_f64().unwrap() < old[side].as_f64().unwrap() / 4.0)
                && held_readout_matches(readout, row)
        });
        (reset && a.tree().by_id("mixer.peaks.reset").is_none()).then_some(())
    });
}

#[test]
#[ignore = "holds a Studio send fader while the API disconnects its bus"]
fn ci_07_disconnecting_a_send_cancels_its_fader() {
    let app = App::start(Opts::default());
    let track = command(&app, json!({"cmd":"add_track","name":"Keys"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let bus = command(&app, json!({"cmd":"add_bus","name":"Echo"}))["created"][0]["bus"]
        .as_u64()
        .unwrap();
    app.click(&app.by_id(&format!("track.{track}.select")));
    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("studio.mixer"));
    let send = format!("mixer.track.{track}.send.{bus}");
    let level = format!("{send}.level");
    app.click(&app.by_id(&send));
    app.drag_then(&app.by_id(&level), 24.0, 0.0, || {
        command(
            &app,
            json!({"cmd":"set_send","track":track,"bus":bus,"level":null}),
        );
        app.until("the disconnected send loses its fader", 5.0, |a| {
            a.tree().by_id(&level).is_none().then_some(())
        });
    });
    // Fence the released gesture with a later command on the same conductor.
    command(&app, json!({"cmd":"set_tempo","bpm":118}));
    assert_eq!(
        get(&app, "/api/project")["project"]["tracks"][0]["sends"],
        json!([])
    );
}

#[test]
#[ignore = "holds a Studio slider across an insert replacement on the private display"]
fn ci_07_replacing_an_insert_cancels_its_parameter_drag() {
    let app = App::start(Opts::default());
    let bus = command(&app, json!({"cmd":"add_bus","name":"Echo"}))["created"][0]["bus"].clone();
    let add = |strip: Value| {
        command(
            &app,
            json!({"cmd":"add_insert","strip":strip,"plugin":"clap:kapellmeister.test.delay"}),
        )["created"][0]["insert"]
            .as_u64()
            .unwrap()
    };
    let insert = add(json!({"kind":"bus","bus":bus}));
    let helper = |app: &App| {
        let engine = get(app, "/api/engine");
        engine["strips"]
            .as_array()?
            .iter()
            .find(|s| s["slot"] == json!({"kind":"insert","insert":insert}))?["pid"]
            .as_u64()
    };
    let params = format!("/api/engine/params?insert={insert}");
    let gain = |app: &App| {
        let (_, body) = app.get(&params);
        body.as_array()?.iter().find(|p| p["id"] == 1)?["value"].as_f64()
    };
    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("studio.mixer"));
    app.until("the original insert starts at unity", 15.0, |a| {
        (gain(a)? == 1.0).then_some(())
    });
    let original_pid = helper(&app).unwrap();
    app.click(&app.by_id(&format!("mixer.insert.{insert}.expand")));
    let mut knob = app.by_id(&format!("mixer.insert.{insert}.param.1"));
    // The slider's label and value share its response. Start inside the rail.
    let [x, y, _, bottom] = knob.bounds.unwrap();
    knob.bounds = Some([x + 20.0, y, x + 20.0, bottom]);
    app.drag_then(&knob, 45.0, 0.0, || {
        app.until("the held fader changes the live gain", 5.0, |a| {
            ((gain(a)? - 1.0).abs() > 0.05).then_some(())
        });
        assert_eq!(app.post("/api/undo", Value::Null).0, 200);
        app.until("undo unloads the bus effect", 10.0, |a| {
            (helper(a).is_none() && gain(a).is_none()).then_some(())
        });
        assert_eq!(add(json!({"kind":"master"})), insert);
        app.until("a new helper serves the master effect", 15.0, |a| {
            (helper(a)? != original_pid).then_some(gain(a)?)
        });
    });
    let project = get(&app, "/api/project");
    let replacement = &project["project"]["master"]["inserts"][0];
    assert_eq!(replacement["id"], insert);
    assert!(
        replacement["params"].get("1").is_none(),
        "released gesture edited replacement: {replacement}"
    );
    assert_eq!(gain(&app), Some(1.0));
    assert_eq!(app.post("/api/undo", Value::Null).0, 200);
    assert_eq!(
        get(&app, "/api/project")["project"]["master"]["inserts"],
        json!([]),
        "the replacement itself is the most recent undo step"
    );
}

fn meters_agree(
    app: &App,
    strips: &[(Value, String, &str)],
    check: impl Fn(&str, &Value) -> bool,
) -> bool {
    let meters = get(app, "/api/meters");
    let rows = meters["strips"].as_array().unwrap();
    let tree = app.tree();
    strips.iter().all(|(strip, id, name)| {
        let Some(row) = rows.iter().find(|row| row["strip"] == *strip) else {
            return false;
        };
        tree.by_id(id).is_some_and(|node| {
            node.role == "Meter"
                && node.name() == Some(format!("{name} stereo level").as_str())
                && node
                    .value
                    .as_deref()
                    .is_some_and(|readout| check(readout, row))
        })
    })
}

fn live_levels_match(readout: &str, row: &Value) -> bool {
    if row["level"][0].as_f64().unwrap() < 0.001 {
        return false;
    }
    let mut lines = readout.split(" · ");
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
    // Wait for the live reading to decay by 12 dB while the peak stays high.
    [0, 1].into_iter().all(|side| {
        row["level"][side].as_f64().unwrap() < row["held"][side].as_f64().unwrap() / 4.0
    }) && held_readout_matches(readout, row)
}

fn held_readout_matches(readout: &str, row: &Value) -> bool {
    let mut lines = readout.split(" · ");
    let held = &row["held"];
    [0, 1].into_iter().all(|side| {
        let gain = held[side].as_f64().unwrap() as f32;
        let db = if gain == 0.0 {
            "−∞".to_owned()
        } else {
            format!("{:.1}", 20.0 * gain.log10())
        };
        lines
            .next()
            .is_some_and(|line| line.ends_with(&format!(", held {db} dBFS")))
    })
}
