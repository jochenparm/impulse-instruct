//! Editing a selected track's devices in the window.
use serde_json::json;

use crate::app::{App, Opts, SINE};
use crate::producer::{log_since, project, rev, submit};

const OCTAVE: &str = "clap:kapellmeister.test.octave";
const DELAY: &str = "clap:kapellmeister.test.delay";
const PLAIN: &str = "clap:kapellmeister.test.plain";

#[test]
#[ignore = "route an effect from the device panel on a virtual display"]
fn ci_next_sidechain() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_track","name":"Hats"},
            {"cmd":"set_instrument","track":0,"plugin":SINE},
            {"cmd":"add_insert","strip":{"kind":"track","track":0},"plugin":DELAY},
            {"cmd":"group_tracks","tracks":[0,1],"name":"Rhythm"},
            {"cmd":"add_bus","name":"Plate"}
        ]),
    );
    let p = project(&app);
    let insert = p["tracks"][1]["inserts"][0]["id"].as_u64().unwrap();
    let group = p["tracks"][0]["id"].as_u64().unwrap();
    let bus = p["buses"][0]["id"].as_u64().unwrap();
    let base = format!("insert.{insert}.sidechain");
    let add_source = || submit(&app, json!([{"cmd":"add_track","name":"Kick"}]));
    add_source();
    let kick = project(&app)["tracks"][3]["id"].as_u64().unwrap();
    let route = |a: &App| project(a)["tracks"][1]["inserts"][0]["sidechain"].clone();
    let open = || {
        let input = app.until("the activated stereo input", 5., |a| {
            let tree = a.tree();
            tree.by_id(&base).filter(|n| !n.disabled).cloned()
        });
        app.click(&input);
        app.by_id(&format!("{base}.meter"));
    };
    let choose = |id: &str| app.click(&app.by_id(&format!("{base}.{id}")));
    let active = |source, enabled| {
        app.until("the chosen input after closing the menu", 5., |a| {
            let shown = route(a);
            (shown == json!({"source": source, "enabled": enabled})
                && a.tree().by_id(&format!("{base}.meter")).is_none())
            .then_some(())
        });
    };
    app.click(&app.by_id("track.0.select"));
    open();
    assert!(app.by_id(&format!("{base}.track.0")).disabled);
    assert!(app.by_id(&format!("{base}.track.{group}")).disabled);
    assert!(!app.by_id(&format!("{base}.bus.{bus}")).disabled);
    let row = || app.by_id(&format!("{base}.track.{kick}"));
    app.drag_with(
        &row(),
        0.,
        0.,
        || {
            assert_eq!(app.post("/api/undo", json!({})).0, 200);
            add_source();
        },
        || assert_eq!(row().name(), Some("Kick")),
    );
    // A long hold can exceed egui's click interval. In that case release
    // cancels the click and the menu stays open until explicitly dismissed.
    assert!(route(&app).is_null());
    if app.tree().by_id(&format!("{base}.meter")).is_some() {
        app.key("Escape");
    }
    app.until(
        "the picker to close without routing the replacement",
        5.,
        |a| {
            (a.tree().by_id(&format!("{base}.meter")).is_none() && route(a).is_null()).then_some(())
        },
    );
    open();
    app.click(&row());
    let source = json!({"kind":"track","track":kick});
    active(source.clone(), true);
    open();
    app.shot("sidechain");
    choose("enable");
    active(source, false);
    open();
    choose(&format!("bus.{bus}"));
    active(json!({"kind":"bus","bus":bus}), true);
    app.resize(800, 500);
    let title = app.by_id(&format!("insert.{insert}.title"));
    for _ in 0..3 {
        app.scroll_down(&title);
    }
    app.until("the entire sidechain button fits in Detail", 5., |a| {
        (a.tree().by_id(&base)?.bounds?[3] < 500.).then_some(())
    });
    open();
    app.shot("sidechain-minimum");
    choose("none");
    app.until("detached sidechain", 5., |a| {
        route(a).is_null().then_some(())
    });
    app.key("ctrl+z");
    active(json!({"kind":"bus","bus":bus}), true);

    app.resize(1440, 900);
    submit(
        &app,
        json!([{"cmd":"add_insert","strip":{"kind":"bus","bus":bus},"plugin":PLAIN}]),
    );
    let plate = project(&app)["buses"][0]["inserts"][0]["id"]
        .as_u64()
        .unwrap();
    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("studio.mixer"));
    app.click(&app.by_id(&format!("mixer.insert.{plate}.sidechain")));
    let menu = format!("insert.{plate}.sidechain");
    assert!(app.by_id(&format!("{menu}.track.0")).disabled);
    app.click(&app.by_id(&format!("{menu}.track.{kick}")));
    app.until("the return listens to Kick", 5., |a| {
        (project(a)["buses"][0]["inserts"][0]["sidechain"]["source"]
            == json!({"kind":"track","track":kick}))
        .then_some(())
    });
}

#[test]
#[ignore = "the track settings dialog on a virtual display"]
fn ci_next_track_settings() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    let add = |name| submit(&app, json!([{"cmd":"add_track","name":name}]));
    let click = |id| app.click(&app.by_id(id));
    add("Reed");
    click("track.0.select");
    click("track.0.settings");
    click("track.0.rename");
    app.key("ctrl+a");
    app.type_text("Brass");
    click("track.0.apply");
    app.until("the track name changes", 5., |a| {
        (project(a)["tracks"][0]["name"] == "Brass" && a.tree().by_id("track.0.rename").is_none())
            .then_some(())
    });
    click("track.0.settings");
    click("track.0.rename");
    app.key("ctrl+a");
    app.type_text("Horn");
    for _ in 0..2 {
        assert_eq!(app.post("/api/undo", json!({})).0, 200);
    }
    add("Brass");
    // Both tracks have the same id and name. The old header stays
    // selected until a frame paints the replacement.
    let replacement = app.until("the unselected replacement track", 10., |a| {
        a.tree()
            .by_id("track.0.select")
            .filter(|n| n.name() == Some("Brass") && n.toggled == Some(false) && n.bounds.is_some())
            .cloned()
    });
    app.click(&replacement);
    app.by_id("track.0.settings");
    assert!(
        app.tree().by_id("track.0.apply").is_none(),
        "a draft belongs only to the original track"
    );
}

#[test]
#[ignore = "the device power button and live plugin window on a private display"]
fn ci_next_instrument_power() {
    use crate::app::Signal;
    use crate::step02::{add_track, load_instrument, open_editor, until_running};

    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    add_track(&app);
    load_instrument(&app, "KM Test Sine");
    open_editor(&app);
    let title = "Track 1: KM Test Sine";
    let editor = app.plugin_window(title);
    app.until_painted(&editor, (0, 0), editor.size);
    let pid = || {
        app.get("/api/engine").1["strips"][0]["pid"]
            .as_u64()
            .unwrap()
    };
    let helper = pid();
    let power = |value| {
        app.until("instrument power in the project and on the card", 5., |a| {
            let bypassed = project(a)["tracks"][0]["instrument"]["bypass"]
                .as_bool()
                .unwrap_or(false);
            let tree = a.tree();
            (bypassed == value
                && tree.by_id("device.0.bypass")?.toggled == Some(value)
                && (tree.by_id("device.0.status")?.name()? == "Bypassed") == value)
                .then_some(())
        });
        assert_eq!(pid(), helper);
        assert_eq!(app.plugin_window(title).id, editor.id);
    };
    app.click(&app.by_id("device.0.bypass"));
    power(true);
    app.shot("instrument-off");
    assert_eq!(app.post("/api/undo", json!({})).0, 200);
    power(false);
    assert_eq!(app.post("/api/redo", json!({})).0, 200);
    power(true);
    submit(
        &app,
        json!([{"cmd":"set_param","track":0,"plugin":SINE,"id":1,"value":0.75}]),
    );
    app.raise(&editor);
    app.until("the bypassed editor reflects the new gain", 5., |a| {
        (a.pixel_of(&editor, (150, 32)) == a.pixel_of(&editor, (10, 32))
            && a.pixel_of(&editor, (150, 32)) != a.pixel_of(&editor, (240, 32)))
        .then_some(())
    });
    app.resize(800, 500);
    app.shot("instrument-off-minimum");
    app.stop(Signal::TERM);
    app.restart();
    until_running(&app, "KM Test Sine");
    let instrument = &project(&app)["tracks"][0]["instrument"];
    assert_eq!(instrument["bypass"], true);
    assert_eq!(instrument["params"]["1"], 0.75);
}

#[test]
#[ignore = "the device preset menu on a virtual display"]
fn ci_next_device_presets() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Lead"},
            {"cmd":"set_instrument","track":0,"plugin":SINE}
        ]),
    );
    app.click(&app.by_id("track.0.select"));
    let gain = |app: &App| app.get("/api/engine/params?track=0").1[0]["value"].as_f64();
    let pid = || {
        app.get("/api/engine").1["strips"][0]["pid"]
            .as_u64()
            .unwrap()
    };
    app.until("the original sound", 5., |app| {
        (gain(app) == Some(0.5)).then_some(())
    });
    let helper = pid();
    app.click(&app.by_id("device.0.presets"));
    let quiet = app.by_id("device.0.preset.0");
    assert_eq!(quiet.name(), Some("Quiet · lead"));
    app.shot("device-presets");
    app.click(&quiet);
    app.until("the selected preset", 5., |app| {
        (gain(app) == Some(0.25)).then_some(())
    });
    assert_eq!(pid(), helper);
    app.key("ctrl+z");
    app.until("Undo restores the original sound", 5., |app| {
        (gain(app) == Some(0.5)).then_some(())
    });
    assert_eq!(pid(), helper);
    submit(
        &app,
        json!([{"cmd":"add_insert","strip":{"kind":"track","track":0},"plugin":DELAY}]),
    );
    let insert = &project(&app)["tracks"][0]["inserts"][0]["id"];
    app.click(&app.by_id(&format!("insert.{insert}.presets")));
    // The effect shares the bundle, but Quiet belongs only to the instrument.
    let effect = app.by_id(&format!("insert.{insert}.preset.0"));
    assert_eq!(effect.name(), Some("Untagged"));
    assert!(
        app.tree()
            .by_id(&format!("insert.{insert}.preset.1"))
            .is_none()
    );
    app.key("Escape");
    app.resize(800, 500);
    app.click(&app.by_id("device.0.presets"));
    app.by_id("device.0.preset.0");
    app.shot("device-presets-minimum");
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_parameter_player() {
    let app = App::start(Opts {
        script: Some(json!({ "producer": [
            { "calls": [
                ["set_param", {"track":0,"plugin":SINE,"id":1,"value":0.25}],
            ] },
            { "text": "Bass gain lowered." }
        ] })),
        ..Opts::default()
    });
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"set_instrument","track":0,"plugin":SINE}
        ]),
    );
    app.click(&app.by_id("track.0.select"));
    let gain = "device.0.param.1";
    let before = app.by_id(gain);
    assert_eq!(before.name(), Some("gain"));
    crate::producer::ask_next(&app, "turn the bass down");
    let agent_gain = |a: &App| project(a)["tracks"][0]["instrument"]["params"]["1"].as_f64();
    app.until("the Producer's edit lands", 10.0, |a| {
        (agent_gain(a) == Some(0.25)).then_some(())
    });
    let check = |marked| {
        app.hover(&app.by_id(gain));
        app.until("the gain tooltip describes the last edit", 5.0, |a| {
            a.tree()
                .nodes
                .iter()
                .any(|n| {
                    n.name().is_some_and(|s| {
                        s.starts_with("gain · ") && s.contains("Producer changed gain") == marked
                    })
                })
                .then_some(())
        });
    };
    check(true);
    app.shot("parameter-player");
    app.drag(&app.by_id(gain), 0.0, -20.0);
    app.until("the manual gain change lands", 5.0, |a| {
        (agent_gain(a)? > 0.25).then_some(())
    });
    check(false);
    app.key("ctrl+z");
    app.until("Undo restores the Producer's gain", 5.0, |a| {
        (agent_gain(a) == Some(0.25)).then_some(())
    });
    check(true);
}

#[test]
#[ignore = "drives Browser drops into Scenes on a virtual display"]
fn ci_drop_between_scene_tracks() {
    let app = App::start(Opts::default());
    app.fullscreen();
    app.expand_rail("browser");
    let add = |name| submit(&app, json!([{"cmd":"add_track","name":name}]));
    add("Bass");
    add("Lead");
    let drag = |held: &dyn Fn()| {
        let row = app.by_id(&format!("browser.instruments.{SINE}"));
        let (x, y) = row.center().unwrap();
        let left = app.by_id("track.0.select").bounds.unwrap();
        let right = app.by_id("track.1.select").bounds.unwrap();
        let mid = (left[2] + right[0]) / 2.0;
        app.drag_then(&row, mid - x, (left[1] + left[3]) / 2.0 - y, held);
    };
    let before = project(&app);
    drag(&|| {
        app.by_id("scenes.track.gap.1");
        app.shot("track-drop");
    });
    app.until(
        "one new track and its instrument between Bass and Lead",
        5.0,
        |app| {
            let p = project(app);
            let t = p["tracks"].as_array()?;
            (t.len() == 3
                && t[1]["instrument"]["plugin"] == SINE
                && t[0] == before["tracks"][0]
                && t[2] == before["tracks"][1]
                && app.tree().by_id("track.2.select")?.toggled == Some(true))
            .then_some(())
        },
    );
    app.by_id("device.2.card");
    app.key("ctrl+z");
    app.until("one Undo restores both neighbours", 5.0, |app| {
        (project(app) == before && app.tree().by_id("track.2.select").is_none()).then_some(())
    });

    // Replace the right neighbour after the gap has been highlighted.
    drag(&|| {
        app.by_id("scenes.track.gap.1");
        assert_eq!(app.post("/api/undo", json!({})).0, 200);
        add("Reed");
        app.until("the same track number has a new owner", 5.0, |a| {
            (a.tree().by_id("track.1.select")?.name()? == "Reed").then_some(())
        });
    });
    app.by_id("scenes.track.drop.error");
    let after = project(&app);
    assert_eq!(after["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(after["tracks"][0], before["tracks"][0]);
    assert_eq!(after["tracks"][1]["name"], "Reed");
    assert!(after["tracks"][1]["instrument"].is_null());
    app.key("ctrl+z");
    app.until("the refused drop leaves Reed as the last edit", 5.0, |a| {
        (project(a)["tracks"] == json!([before["tracks"][0]])).then_some(())
    });
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_held_browser_insert() {
    let app = App::start(Opts::default());
    app.expand_rail("browser");
    app.fullscreen();
    let add = || submit(&app, json!([{"cmd":"add_track","name":"Bass"}]));
    add();
    app.click(&app.by_id("track.0.select"));
    app.by_id("track.0.settings");
    app.click(&app.by_id("browser.group.effects"));
    app.click(&app.by_id(&format!("browser.effects.{OCTAVE}")));
    let insert = || {
        app.until("Insert Octave on Bass", 5.0, |a| {
            let tree = a.tree();
            (tree.by_id("browser.inspector.name")?.name()? == "KM Test Octave").then_some(())?;
            let button = tree.by_id("browser.load")?;
            (button.name() == Some("Insert on Bass") && !button.disabled).then(|| button.clone())
        })
    };
    let held = insert();
    let mut created = 0;
    app.drag_with(
        &held,
        0.0,
        0.0,
        || {
            assert_eq!(app.post("/api/undo", json!(null)).0, 200);
            add();
            created = rev(&app);
        },
        || {
            // The replacement really is under the pointer when the button comes up.
            let (x, y) = held.center().unwrap();
            let [l, t, r, b] = insert().bounds.unwrap();
            assert!(l < x && x < r && t < y && y < b);
        },
    );
    let fresh = insert();
    assert_eq!(rev(&app), created);
    assert!(project(&app)["tracks"][0]["inserts"][0].is_null());
    app.click(&fresh);
    app.until("a fresh click inserts once on the new Bass", 5.0, |a| {
        (project(a)["tracks"][0]["inserts"][0]["plugin"] == OCTAVE).then_some(())
    });
    assert_eq!(rev(&app), created + 1);

    // Both drags end on the same visible gap, but Undo can replace the
    // neighbouring devices with new instances carrying the very same IDs.
    let undo = || assert_eq!(app.post("/api/undo", json!({})).0, 200);
    undo();
    let insert =
        |plugin| json!({"cmd":"add_insert","strip":{"kind":"track","track":0},"plugin":plugin});
    let pair = || submit(&app, json!([insert(DELAY), insert(PLAIN)]));
    pair();
    let original = project(&app)["tracks"][0]["inserts"].clone();
    let delay = format!("insert.{}.title", original[0]["id"]);
    let plain = format!("insert.{}.title", original[1]["id"]);
    let gap = || {
        app.until("Delay and Plain drawn before the drop slot", 5.0, |a| {
            let tree = a.tree();
            (tree.by_id(&delay)?.name()? == "KM Test Delay"
                && tree.by_id(&plain)?.name()? == "KM Test Plain"
                && tree.by_id(&delay)?.center()?.0 < tree.by_id(&plain)?.center()?.0)
                .then_some(())?;
            tree.by_id("device.chain.end")?.bounds
        })
    };
    let first = format!("insert.{}", original[0]["id"].as_u64().unwrap());
    let grip = format!("{first}.grip");
    for source in [
        format!("browser.effects.{PLAIN}"),
        delay.clone(),
        grip.clone(),
    ] {
        let [left, top, right, bottom] = gap();
        let (tx, ty) = ((left + right) / 2.0, (top + bottom) / 2.0);
        let from = app.by_id(&source);
        let (x, y) = from.center().unwrap();
        let mut replaced = 0;
        app.drag_then(&from, tx - x, ty - y, || {
            undo();
            app.until("the original devices disappear", 5.0, |a| {
                a.tree().by_id(&delay).is_none().then_some(())
            });
            pair();
            let [l, t, r, b] = gap();
            assert!(
                l < tx && tx < r && t < ty && ty < b,
                "the release must hit the new slot"
            );
            assert_eq!(project(&app)["tracks"][0]["inserts"], original);
            replaced = rev(&app);
        });
        // A later edit drains the release through the conductor.
        submit(&app, json!([{"cmd":"set_tempo","bpm":135}]));
        assert_eq!(project(&app)["tracks"][0]["inserts"], original, "{source}");
        assert_eq!(
            rev(&app),
            replaced + 1,
            "an old drag must not add an undo step"
        );
        undo();
    }

    let [l, t, r, b] = gap();
    let handle = app.by_id(&grip);
    let (x, y) = handle.center().unwrap();
    app.drag(&handle, (l + r) / 2.0 - x, (t + b) / 2.0 - y);
    app.until("the grip moves Delay after Plain", 5.0, |a| {
        (project(a)["tracks"][0]["inserts"][1] == original[0]).then_some(())
    });
    undo();
    assert_eq!(project(&app)["tracks"][0]["inserts"], original);

    // The title, position, plugin and number can all be identical after
    // Undo. Neither the power button nor the open menu owns the replacement.
    let options = format!("{first}.options");
    for action in ["bypass", "down", "remove"] {
        gap();
        if action != "bypass" {
            app.click(&app.by_id(&options));
        }
        let held = app.by_id(&format!("{first}.{action}"));
        let mut replaced = 0;
        app.drag_with(
            &held,
            0.0,
            0.0,
            || {
                undo();
                pair();
                replaced = rev(&app);
            },
            || {
                gap();
                assert_eq!(project(&app)["tracks"][0]["inserts"], original);
            },
        );
        submit(&app, json!([{"cmd":"set_tempo","bpm":135}]));
        assert_eq!(project(&app)["tracks"][0]["inserts"], original, "{action}");
        assert_eq!(rev(&app), replaced + 1, "{action} added a stale undo step");
        undo();
        if app.tree().by_id(&format!("{first}.remove")).is_some() {
            app.key("Escape");
        }
    }

    app.click(&app.by_id(&options));
    app.click(&app.by_id(&format!("{first}.down")));
    app.until("a fresh Move later reorders the new devices", 5.0, |a| {
        (project(a)["tracks"][0]["inserts"][1] == original[0]).then_some(())
    });
    undo();
    assert_eq!(project(&app)["tracks"][0]["inserts"], original);
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_midi_effect_chain() {
    use crate::{sound, step02};
    let app = App::start(Opts::default());
    app.fullscreen();
    step02::add_track(&app);
    step02::load_instrument(&app, "KM Test Sine");
    app.click(&app.by_id("browser.group.effects"));
    app.click(&app.by_id(&format!("browser.effects.{OCTAVE}")));
    let load = app.until("the Octave effect to be selected", 5.0, |a| {
        let tree = a.tree();
        (tree.by_id("browser.inspector.name")?.name()? == "KM Test Octave").then_some(())?;
        (tree.by_id("browser.inspector.tag.0")?.name()? == "MIDI effect").then_some(())?;
        tree.by_id("browser.load").filter(|b| !b.disabled).cloned()
    });
    app.click(&load);
    step02::until_running(&app, "KM Test Octave");
    let p = project(&app);
    let track = &p["tracks"][0];
    assert_eq!(track["instrument"]["plugin"], SINE);
    let effect = &track["inserts"][0];
    assert_eq!(effect["plugin"], OCTAVE);
    assert_eq!(effect["midi_effect"], true);
    let id = effect["id"].as_u64().unwrap();
    app.until("the MIDI effect to precede the instrument", 5.0, |a| {
        let tree = a.tree();
        let midi = tree.by_id(&format!("insert.{id}.card"))?.center()?;
        let sine = tree.by_id("device.0.card")?.center()?;
        (midi.0 < sine.0).then_some(())
    });
    let tree = app.tree();
    assert!(tree.by_id(&format!("insert.{id}.sidechain")).is_none());
    assert!(tree.by_id("device.0.sidechain").is_none());
    app.shot("midi-effect");

    submit(
        &app,
        json!([{
            "cmd":"add_clip","track":0,"bars":1,"launch":true,
            "notes":[{"start":0,"len":3840,"pitch":69,"vel":100}]
        }]),
    );
    app.click(&app.by_id("transport.play"));
    app.until("an audible note", 10.0, |a| {
        a.get("/api/meters").1["strips"]
            .as_array()?
            .iter()
            .any(|s| s["level"][0].as_f64().is_some_and(|level| level > 0.))
            .then_some(())
    });
    let sound = app.record_sink(0.5);
    let pitch = sound::pitch_hz(&sound, sound::RATE).expect("a pitched note");
    assert!(
        (pitch - 880.).abs() < 8.8,
        "expected A5, measured {pitch} Hz"
    );
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_next_device_chain() {
    let app = App::start(Opts::default());
    app.expand_rail("browser");
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Lead"},
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_insert","strip":{"kind":"track","track":0},"plugin":DELAY}
        ]),
    );
    let delay = project(&app)["tracks"][0]["inserts"][0]["id"]
        .as_u64()
        .unwrap();
    // An instrument dragged to Lead must go there even with Bass selected.
    app.click(&app.by_id("track.1.select"));
    app.by_id("track.1.settings");
    let click = |id: &str| app.click(&app.by_id(id));
    let end = app.by_id("device.chain.end").bounds.unwrap();
    let add = app.by_id("device.add").bounds.unwrap();
    assert!(app.tree().by_id("device.chain.out").is_none());
    assert_eq!(add, end, "the entire empty slot should open the picker");
    let [left, top, right, bottom] = add;
    let mut edge = app.by_id("device.add");
    edge.bounds = Some([left, top, right, top + (bottom - top) / 3.0]);
    app.click(&edge);
    app.by_id(&format!("device.add.{SINE}"));
    app.key("Escape");
    app.until("the device picker closes", 5.0, |a| {
        a.tree()
            .by_id(&format!("device.add.{SINE}"))
            .is_none()
            .then_some(())
    });
    // A track-level controller remains editable even without a plugin card.
    click("modulator.midi");
    click("modulator.apply");
    let cc = app.by_id("modulator.cc.1");
    app.shot("device-track-modulation");
    app.click(&cc);
    click("modulator.remove");
    app.until("the controller is removed", 5.0, |a| {
        (a.tree().by_id("modulator.cc.1").is_none()
            && project(a)
                .get("modulators")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)))
        .then_some(())
    });
    let drag_to = |source: &str, target: &str| {
        let row = app.by_id(source);
        let (x, y) = row.center().unwrap();
        let (tx, ty) = app.by_id(target).center().unwrap();
        app.drag(&row, tx - x, ty - y);
    };
    drag_to(&format!("browser.instruments.{SINE}"), "track.0.select");
    app.until("the browser instrument lands on Lead", 5.0, |a| {
        let p = project(a);
        (p["tracks"][0]["instrument"]["plugin"] == SINE && p["tracks"][1]["instrument"].is_null())
            .then_some(())
    });
    app.click(&app.by_id("track.0.select"));
    app.by_id(&format!("insert.{delay}.card"));
    let latency = |frames| {
        let label = format!("Latency {frames} frames");
        app.until(&label, 5.0, |a| {
            (a.tree().by_id("device.chain.latency")?.name()? == label).then_some(())
        });
    };
    latency(100);
    app.click(&app.by_id("view.timeline"));
    app.until("Timeline is showing Lead's device chain", 5.0, |a| {
        let t = a.tree();
        (t.by_id("view.timeline")?.toggled == Some(true) && t.by_id("track.0.settings").is_some())
            .then_some(())
    });
    drag_to(&format!("browser.instruments.{SINE}"), "track.1.select");
    app.until(
        "the Timeline drop loads Bass while Lead stays selected",
        5.0,
        |a| {
            let p = project(a);
            (p["tracks"][1]["instrument"]["plugin"] == SINE
                && p["tracks"][0]["instrument"]["plugin"] == SINE
                && a.tree().by_id("track.0.settings").is_some())
            .then_some(())
        },
    );
    app.click(&app.by_id("browser.group.effects"));
    drag_to(&format!("browser.effects.{PLAIN}"), "device.chain.end");
    let plain = app.until(
        "the browser effect is inserted after Lead's delay",
        5.0,
        |a| {
            let p = project(a);
            let inserts = p["tracks"][0]["inserts"].as_array()?;
            (inserts.len() == 2
                && inserts[0]["id"] == delay
                && inserts[0]["plugin"] == DELAY
                && inserts[1]["plugin"] == PLAIN
                && p["tracks"][1]["inserts"].as_array()?.is_empty())
            .then(|| inserts[1]["id"].as_u64())
            .flatten()
        },
    );
    // Both KM Test Delay and KM Test Plain delay the signal by 100 frames.
    latency(200);
    // A running plugin can still show a Late warning in place of its input.
    let rows = app.until(
        "both sidechain inputs beside their status pills",
        5.0,
        |a| {
            let tree = a.tree();
            let row = |id| {
                let input = tree.by_id(&format!("insert.{id}.sidechain"))?;
                let status = tree.by_id(&format!("insert.{id}.status"))?;
                Some((input.disabled, input.bounds?, status.bounds?))
            };
            Some([row(plain)?, row(delay)?])
        },
    );
    for (disabled, input, status) in rows {
        assert!(!disabled, "both effects expose an auxiliary input");
        assert!(
            input[2] <= status[0],
            "input {input:?} overlaps status {status:?}"
        );
    }
    let instrument = app.by_id("device.0.card").center().unwrap();
    let delay_card = app.by_id(&format!("insert.{delay}.card"));
    let plain_title = app.by_id(&format!("insert.{plain}.title"));
    let (from_x, from_y) = plain_title.center().unwrap();
    let [left, top, right, bottom] = delay_card.bounds.unwrap();
    assert!(
        instrument.0 < left && right < from_x,
        "devices follow signal order"
    );
    // Drag the plain effect ahead of the delay, into the left half of its card.
    app.drag(
        &plain_title,
        (left + (right - left) * 0.25) - from_x,
        (top + bottom) / 2.0 - from_y,
    );
    app.until("the plain insert moves in front of the delay", 5.0, |a| {
        let p = project(a);
        (p["tracks"][0]["inserts"][0]["id"] == plain && p["tracks"][0]["inserts"][1]["id"] == delay)
            .then_some(())
    });
    app.until("the reordered cards reach the window", 5.0, |a| {
        let tree = a.tree();
        let plain_x = tree.by_id(&format!("insert.{plain}.card"))?.center()?.0;
        let delay_x = tree.by_id(&format!("insert.{delay}.card"))?.center()?.0;
        (plain_x < delay_x).then_some(())
    });
    click(&format!("insert.{delay}.bypass"));
    app.until("the delay is bypassed", 5.0, |a| {
        (project(a)["tracks"][0]["inserts"][1]["bypass"] == true).then_some(())
    });
    latency(100);
    let knob = app.by_id("device.0.param.1");
    assert_eq!(knob.name(), Some("gain"));
    let before = rev(&app);
    app.drag(&knob, 0.0, -20.0);
    app.until("the gain edit reaches the instrument", 5.0, |a| {
        (project(a)["tracks"][0]["instrument"]["params"]["1"].as_f64()? > 0.5).then_some(())
    });
    let edits = log_since(&app, before);
    assert_eq!(edits.len(), 1, "one drag is a single undo step");
    assert_eq!(edits[0]["label"], "Set gain");
    let before = rev(&app);
    let lock = json!({"kind":"param","id":{"track":0,"id":1}});
    app.click_with(&app.by_id("device.0.param.1"), "ctrl");
    app.until("the gain knob is locked", 5.0, |a| {
        project(a)["locks"]
            .as_array()?
            .contains(&lock)
            .then_some(())
    });
    let edits = log_since(&app, before);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["label"], "Change parameter lock");
    app.until("the locked knob shows its lock", 5.0, |a| {
        a.tree().by_id("device.0.param.1.locked").map(|_| ())
    });
    app.right_click(&app.by_id("device.0.param.1"));
    let lock_id = "device.0.param.1.lock";
    let unlock = app.until("the gain menu shows its lock is on", 5.0, |a| {
        a.tree()
            .by_id(lock_id)
            .filter(|n| n.toggled == Some(true))
            .cloned()
    });
    app.click(&unlock);
    // The knob stays in the tree underneath its popup. egui hit-tests against
    // the previous frame, so wait for the popup to be gone across a frame.
    let mut closed_frame = None;
    let knob = app.until("unlocked gain knob with its menu dismissed", 5.0, |a| {
        let tree = a.tree();
        if tree.by_id(lock_id).is_some()
            || tree.by_id("device.0.param.1.locked").is_some()
            || !project(a)["locks"].as_array()?.is_empty()
        {
            closed_frame = None;
            return None;
        }
        let gain = tree.by_id("device.0.param.1")?;
        (tree.frame > *closed_frame.get_or_insert(tree.frame)
            && !gain.disabled
            && gain.name() == Some("gain")
            && gain.center().is_some())
        .then(|| gain.clone())
    });
    app.right_click(&knob);
    click("device.0.param.1.modulate");
    app.shot("parameter-modulator");
    click("modulator.apply");
    app.until("the gain modulator is attached", 5.0, |a| {
        let p = project(a);
        (p["modulators"][0]["track"] == 0 && p["modulators"][0]["target"]["id"] == 1).then_some(())
    });
    app.drag(&app.by_id("panel.detail.resize"), 0.0, -100.0);
    let beneath = |device: &str, control: &str| {
        let (parent, child, scale) = app.until("device and modulation in one frame", 5.0, |a| {
            let t = a.tree();
            Some((
                t.by_id(&format!("{device}.card"))?.bounds?,
                t.by_id(&format!("{device}.{control}"))?.bounds?,
                t.pixels_per_point,
            ))
        });
        assert!(
            parent[0] <= child[0] && child[2] <= parent[2] && parent[3] < child[1],
            "{device}.{control} must sit below its device: {parent:?} {child:?}"
        );
        assert!(app.client_contains(child, scale));
    };
    beneath("device.0", "mod.1");
    let effect = format!("insert.{plain}");
    beneath(&effect, "mod.add");
    click(&format!("{effect}.mod.add"));
    click(&format!("{effect}.mod.add.1"));
    let before = rev(&app);
    click("modulator.apply");
    app.until("the second gain gets its own modulator", 5.0, |a| {
        let p = project(a);
        let lanes = p["modulators"].as_array()?;
        (lanes.len() == 2
            && lanes.iter().any(|m| {
                m["track"] == 0 && m["target"]["insert"] == plain && m["target"]["id"] == 1
            }))
        .then_some(())
    });
    assert_eq!(log_since(&app, before).len(), 1);
    beneath("device.0", "mod.1");
    beneath(&effect, "mod.1");
    app.shot("device-chain");
    app.key("ctrl+z");
    app.until(
        "one Undo takes only the insert's modulator away",
        5.0,
        |a| {
            let t = a.tree();
            t.by_id("device.0.mod.1")?;
            t.by_id(&format!("{effect}.mod.add"))?;
            let p = project(a);
            let lanes = p["modulators"].as_array()?;
            (lanes.len() == 1
                && lanes[0]["target"]["insert"].is_null()
                && lanes[0]["target"]["id"] == 1
                && t.by_id(&format!("{effect}.mod.1")).is_none())
            .then_some(())
        },
    );
    // A clean draft follows an outside edit. A press on Remove still belongs
    // to the old settings, even if the new ones are visible by release.
    click("device.0.mod.1");
    app.by_id("modulator.minimum");
    let remove = app.by_id("modulator.remove");
    app.drag_then(&remove, 0.0, 0.0, || {
        submit(
            &app,
            json!([{"cmd":"set_modulator","track":0,"target":{"kind":"param","insert":null,"id":1},
                "modulator":{"shape":"triangle","period_ticks":960,"min":0.125,"max":0.75}}]),
        );
        app.until("the open draft takes the other writer's range", 5.0, |a| {
            (a.tree().by_id("modulator.minimum")?.value.as_deref()? == "0.125").then_some(())
        });
    });
    submit(&app, json!([{"cmd":"set_tempo","bpm":109}]));
    assert_eq!(project(&app)["modulators"][0]["modulator"]["min"], 0.125);
    click("modulator.remove");
    // Removing the modulator can narrow the instrument and shift every insert.
    // Hit testing still uses the previous frame when the new bounds first appear.
    let mut previous = None;
    let options = app.until("the insert menu button settles after removal", 5.0, |a| {
        let tree = a.tree();
        if tree.by_id("device.0.mod.1").is_some()
            || tree.by_id("modulator.remove").is_some()
            || !project(a)
                .get("modulators")
                .is_none_or(|m| m.as_array().is_some_and(Vec::is_empty))
        {
            previous = None;
            return None;
        }
        let button = tree.by_id(&format!("insert.{plain}.options"))?;
        let bounds = button.bounds?;
        let settled = previous
            .replace((tree.frame, bounds))
            .is_some_and(|(frame, rect)| frame < tree.frame && rect == bounds);
        (settled && !button.disabled && a.client_contains(bounds, tree.pixels_per_point))
            .then(|| button.clone())
    });
    app.click(&options);
    click(&format!("insert.{plain}.remove"));
    app.until("the chain retains just the bypassed delay", 5.0, |a| {
        let p = project(a);
        let inserts = p["tracks"][0]["inserts"].as_array()?;
        (inserts.len() == 1 && inserts[0]["id"] == delay && inserts[0]["bypass"] == true)
            .then_some(())
    });

    latency(0);
    let title = app.by_id("device.0.title");
    let remove_label = format!("Remove {}", title.name().unwrap());
    let before = rev(&app);
    click("device.0.options");
    click("device.0.remove");
    app.until("the instrument is removed", 5.0, |a| {
        project(a)["tracks"][0]["instrument"]
            .is_null()
            .then_some(())
    });
    let edits = log_since(&app, before);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["label"], remove_label);
    app.key("ctrl+z");
    app.until("undo restores the instrument", 5.0, |a| {
        (project(a)["tracks"][0]["instrument"]["plugin"] == SINE).then_some(())
    });

    let summary = "played by Soloist, 2 devices";
    submit(
        &app,
        json!([{"cmd":"set_owner","track":0,"owner":"Soloist"}]),
    );
    let wide = app.find(summary).bounds.unwrap();
    let action = app.by_id("modulator.midi").bounds.unwrap();
    assert!(wide[2] <= action[0] && wide[1] < action[3] && action[1] < wide[3]);

    app.resize(960, 720);
    let tree = app.tree();
    let count = tree.find(summary).unwrap().bounds.unwrap();
    let clip = tree.by_id("detail.clip").unwrap().bounds.unwrap();
    for id in ["track.0.settings", "modulator.midi"] {
        let button = tree.by_id(id).unwrap().bounds.unwrap();
        assert_eq!(
            button[3] - button[1],
            action[3] - action[1],
            "{id} wrapped inside its label"
        );
        for label in [count, clip] {
            assert!(
                label[2] <= button[0]
                    || button[2] <= label[0]
                    || label[3] <= button[1]
                    || button[3] <= label[1],
                "{id} covers the clip tab or track details"
            );
        }
    }

    app.resize(800, 500);
    let compact = app.tree();
    let count = compact.find(summary).unwrap().bounds.unwrap();
    let action = compact.by_id("modulator.midi").unwrap().bounds.unwrap();
    assert!(count[2] <= action[0] && count[1] < action[3] && action[1] < count[3]);
    app.shot("device-chain-minimum");
    let width = 800.0 / app.tree().pixels_per_point;
    app.drag(&app.by_id("panel.browser.resize"), width, 0.0);
    app.expand_rail("band");
    app.drag(&app.by_id("panel.band.resize"), -width, 0.0);
    let tree = app.tree();
    let left = tree.by_id("panel.browser.resize").unwrap().bounds.unwrap()[2];
    let right = tree.by_id("panel.band.resize").unwrap().bounds.unwrap()[0];
    for id in ["track.0.settings", "modulator.midi"] {
        let [x, y, end, bottom] = tree.by_id(id).unwrap().bounds.unwrap();
        assert!(
            left <= x && end <= right && bottom - y == action[3] - action[1],
            "{id} at {x}..{end} must fit on one line between {left} and {right}"
        );
    }
}
