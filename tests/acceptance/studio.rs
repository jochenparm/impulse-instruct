//! Open each Studio page and operate a project route entirely with the real window.
use super::app::{App, Opts, SINE};
use super::keyboard::Keyboard;
use serde_json::json;

mod devices;

fn start_capture(app: &App) -> String {
    app.click(&app.by_id("monitor.capture"));
    // The path can appear in the frame that still offers the start action.
    app.until("the monitor to offer Stop capture", 5., |app| {
        let tree = app.tree();
        let button = tree.by_id("monitor.capture")?;
        if button.name()? != "Stop capture" || button.toggled != Some(true) {
            return None;
        }
        Some(tree.by_id("monitor.capture.path")?.name()?.to_owned())
    })
}

fn stop_capture(app: &App) {
    app.click(&app.by_id("monitor.capture"));
    app.until("capture stopped", 5., |app| {
        let tree = app.tree();
        (tree.by_id("monitor.capture")?.toggled == Some(false)
            && tree.by_id("monitor.capture.path").is_none())
        .then_some(())
    });
}

#[test]
#[ignore = "a private MIDI keyboard and the Studio window"]
fn local_next_studio_monitor_sweep() {
    let keyboard = Keyboard::open();
    let app = App::start(Opts {
        midi_input: Some(keyboard.addr),
        private_midi: true,
        ..Opts::default()
    });
    let track = add_sine_track(&app);
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.studio");
    click("midi.record-arm");
    click(&format!("midi.record-arm.{track}"));
    let dest = app.until("monitor keyboard subscribed", 5., |app| {
        let routes = app.get("/api/midi/routes").1;
        let dest = keyboard.subscriber(i32::try_from(routes["client"].as_i64()?).ok()?)?;
        assert_eq!(routes["ports"].as_array()?.len(), 1);
        Some(dest)
    });
    let file = start_capture(&app);
    for value in [13, 29, 55, 96] {
        keyboard.control_to(dest, 1, 71, value);
    }
    let read = |last| {
        app.until("last raw control reached the monitor", 5., |app| {
            let records = app.get("/api/midi/monitor?since=0").1;
            records
                .as_array()?
                .iter()
                .find(|r| {
                    r["client"] == keyboard.addr.client
                        && r["port"] == keyboard.addr.port
                        && r["dir"] == "in"
                        && r["msg"]["controller"] == 71
                        && r["msg"]["value"] == last
                })
                .and_then(|r| r["seq"].as_u64())
                .map(|seq| format!("monitor.event.{seq}"))
        })
    };
    let row = read(96);
    let first = read(13);
    app.until("one row for four changes", 5., |app| {
        let t = app.tree();
        (t.by_id(&row)?.name()?.contains("13 to 96 in 4 steps") && t.by_id(&first).is_none())
            .then_some(())
    });
    assert_eq!(
        app.by_id(&format!("{row}.route")).name(),
        Some("to Studio keys")
    );
    click("monitor.pause");
    app.until("pause consumed", 5., |app| {
        (app.tree().by_id("monitor.pause")?.name()? == "Resume").then_some(())
    });
    keyboard.control_to(dest, 1, 71, 109);
    let latest = read(109);
    let toggle = |id: &str, visible: bool| {
        click(id);
        app.until("filter applied to the paused rows", 5., |app| {
            let t = app.tree();
            (t.by_id(id)?.toggled == Some(visible)
                && t.by_id(&row).is_some() == visible
                && t.by_id(&latest).is_none())
            .then_some(())
        });
    };
    for id in [
        "monitor.filter.kind.controllers",
        "monitor.filter.direction.in",
        &format!(
            "monitor.filter.port.{}.{}",
            keyboard.addr.client, keyboard.addr.port
        ),
    ] {
        let overflow = app.tree().by_id(id).is_none();
        if overflow {
            click("monitor.filter.more");
        }
        toggle(id, false);
        toggle(id, true);
        if overflow {
            app.key("Escape");
            app.until("filter menu closed", 5., |a| {
                a.tree().by_id(id).is_none().then_some(())
            });
        }
    }
    app.shot("studio-monitor-paused");
    click("monitor.pause");
    app.by_id(&latest);
    stop_capture(&app);
    let values: Vec<_> = std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
        .filter(|r| {
            r["dir"] == "in"
                && r["client"] == keyboard.addr.client
                && r["port"] == keyboard.addr.port
                && r["msg"]["controller"] == 71
        })
        .map(|r| r["msg"]["value"].as_u64().unwrap())
        .collect();
    assert_eq!(values, [13, 29, 55, 96, 109]);
    click("monitor.clear");
    app.until("monitor cleared", 5., |app| {
        app.tree().by_id(&latest).is_none().then_some(())
    });
    monitor_rules(&app, &keyboard, dest, track);
    click("monitor.learn");
    app.by_id("studio.learn.parameter");
}

fn monitor_rules(app: &App, keyboard: &Keyboard, dest: alsa::seq::Addr, track: u64) {
    let from = format!("{}:{}", keyboard.addr.client, keyboard.addr.port);
    let (status, reply) = app.post(
        "/api/cmd",
        json!({
            "cmd":"add_route", "from":{"kind":"port","name":from},
            "to":{"kind":"track","track":track},
            "rules":[
                {"when":{"kinds":["note"]},"then":[{"action":"transpose","semitones":12}]},
                {"when":{"controllers":{"lo":74,"hi":74}},"then":[{"action":"drop"}]}
            ]
        }),
    );
    assert_eq!(status, 200, "{reply}");
    let route = app.until("the route with rules is live", 5., |app| {
        app.get("/api/midi/routes").1["routes"]
            .as_array()?
            .iter()
            .find(|r| r["from"]["name"] == from && r["live"] == true)
            .and_then(|r| r["id"].as_u64())
    });
    keyboard.control_to(dest, 1, 74, 45);
    keyboard.note_to(dest.client, 60, 101, 80);
    // Locate the actual input, transformed output and release in the raw log.
    // Only the displayed rows have routing descriptions.
    let data = app.until("the transposed release reached the track", 5., |app| {
        let data = app.get("/api/midi/monitor?since=0").1;
        data.as_array()?
            .iter()
            .any(|r| {
                r["dir"] == "out"
                    && r["port"] == track
                    && r["msg"]["type"] == "note_off"
                    && r["msg"]["key"] == 72
            })
            .then_some(data)
    });
    let events = data.as_array().unwrap();
    assert!(
        !events
            .iter()
            .any(|r| r["dir"] == "out" && r["msg"]["controller"] == 74)
    );
    let mut matched = 0;
    for r in events {
        let expected = match (r["dir"].as_str(), r["msg"]["type"].as_str()) {
            (Some("in"), Some("control")) if r["msg"]["controller"] == 74 => {
                "dropped by rule 2 to Studio keys"
            }
            (Some("in"), Some("note_on" | "note_off")) if r["msg"]["key"] == 60 => {
                "to Studio keys as C5"
            }
            (Some("out"), Some("note_on" | "note_off")) if r["msg"]["key"] == 72 => {
                "from KM acceptance keyboard"
            }
            _ => continue,
        };
        let route = app.by_id(&format!("monitor.event.{}.route", r["seq"]));
        assert!(
            route.name().is_some_and(|s| s.starts_with(expected)),
            "{r}: {:?}, expected {expected}",
            route.name()
        );
        matched += 1;
    }
    assert_eq!(matched, 5);
    app.shot("studio-monitor-rules");
    app.click(&app.by_id("studio.routing"));
    app.click(&app.by_id(&format!("route.{route}.rules")));
    for (label, count) in [
        ("Notes passed", 1),
        ("Controllers passed", 0),
        ("Dropped by rule 2", 1),
    ] {
        let row = app.by_id(&format!("route.{route}.stats.{label}"));
        assert_eq!(row.name().unwrap(), format!("{label} · {count}"));
    }
    app.shot("studio-routing-traffic");
    app.click(&app.by_id("studio.monitor"));

    for key in [61, 62] {
        keyboard.key_to(dest, key, true);
    }
    let release = |key| {
        format!(
            "monitor.release.in.{}.{}.0.{key}",
            keyboard.addr.client, keyboard.addr.port
        )
    };
    let held = app.by_id(&release(61));
    app.by_id(&release(62));
    app.shot("studio-held-notes");
    app.click(&held);
    app.until(
        "release one transposed key while its neighbour keeps playing",
        5.,
        |app| {
            let tree = app.tree();
            let data = app.get("/api/midi/monitor?since=0").1;
            let released = |key: u8| {
                data.as_array().unwrap().iter().any(|r| {
                    r["dir"] == "out"
                        && r["port"] == track
                        && r["msg"]["type"] == "note_off"
                        && r["msg"]["key"] == key
                })
            };
            assert!(!released(74));
            (released(73)
                && tree.by_id(&release(61)).is_none()
                && tree.by_id(&release(62)).is_some())
            .then_some(())
        },
    );
    let second = app.by_id(&release(62));
    app.drag_then(&second, 0., 0., || {
        keyboard.key_to(dest, 62, false);
        keyboard.key_to(dest, 62, true);
        app.until("the second key was played again", 5., |app| {
            let data = app.get("/api/midi/monitor?since=0").1;
            (data
                .as_array()?
                .iter()
                .filter(|r| {
                    r["dir"] == "out" && r["msg"]["type"] == "note_on" && r["msg"]["key"] == 74
                })
                .count()
                == 2)
                .then_some(())
        });
    });
    app.by_id(&release(62));
    keyboard.key_to(dest, 62, false);
    app.until("the physical release retired the new press", 5., |a| {
        a.tree().by_id(&release(62)).is_none().then_some(())
    });

    keyboard.key_to(dest, 63, true);
    app.by_id(&release(63));
    let (status, reply) = app.post(
        "/api/cmd",
        json!({
            "cmd":"set_route", "route":route, "enabled":false
        }),
    );
    assert_eq!(status, 200, "{reply}");
    app.until(
        "turning off a route releases the press it owned",
        5.,
        |app| {
            let events = app.get("/api/midi/monitor?since=0").1;
            (app.tree().by_id(&release(63)).is_none()
                && events.as_array()?.iter().any(|r| {
                    r["dir"] == "out" && r["msg"]["type"] == "note_off" && r["msg"]["key"] == 75
                }))
            .then_some(())
        },
    );
}

#[test]
#[ignore = "virtual MIDI ports on a private display"]
fn local_next_virtual_note_releases() {
    let keyboard = Keyboard::open();
    let app = App::start(Opts {
        private_midi: true,
        midi_input: Some(keyboard.addr),
        ..Opts::default()
    });
    let tracks = crate::producer::submit(
        &app,
        json!([
            {"cmd":"add_track","name":"One"},{"cmd":"add_track","name":"Two"}
        ]),
    );
    let route = |i: usize, name: &str| json!({"cmd":"add_route","from":{"kind":"virtual","name":name},"to":{"kind":"track","track":tracks[i]["track"]}});
    crate::producer::submit(&app, json!([route(0, "A"), route(1, "B")]));
    app.click(&app.by_id("view.studio"));
    let port = |name: &str| {
        app.until("virtual input ready", 5., |app| {
            let status = app.get("/api/midi/routes").1;
            let port = status["virtual_ports"]
                .as_array()?
                .iter()
                .find(|p| p["name"] == name)?;
            Some(alsa::seq::Addr {
                client: status["client"].as_i64()? as i32,
                port: port["port"].as_i64()? as i32,
            })
        })
    };
    let (a, b) = (port("A"), port("B"));
    let release = |p: alsa::seq::Addr| format!("monitor.release.in.{}.{}.0.60", p.client, p.port);
    keyboard.key_to(a, 60, true);
    keyboard.key_to(b, 60, true);
    let first = app.by_id(&release(a));
    app.by_id(&release(b));
    app.click(&first);
    app.until("release A without releasing B", 5., |app| {
        let tree = app.tree();
        (tree.by_id(&release(a)).is_none() && tree.by_id(&release(b)).is_some()).then_some(())
    });
    keyboard.key_to(a, 60, false);
    app.until(
        "the log keeps the sender of both virtual inputs",
        5.,
        |app| {
            let events = app.get("/api/midi/monitor?since=0").1;
            let mut incoming = events
                .as_array()?
                .iter()
                .filter(|r| {
                    r["dir"] == "in"
                        && r["client"] == keyboard.addr.client
                        && r["port"] == keyboard.addr.port
                })
                .map(|r| &r["msg"]["type"]);
            (incoming.next()? == "note_on"
                && incoming.next()? == "note_on"
                && incoming.next()? == "note_off")
                .then_some(())
        },
    );
    app.by_id(&release(b));
    keyboard.key_to(b, 60, false);
    app.until("releasing B leaves no stale input", 5., |app| {
        let tree = app.tree();
        [a, b, keyboard.addr]
            .iter()
            .all(|p| tree.by_id(&release(*p)).is_none())
            .then_some(())
    });
}

#[test]
#[ignore = "opens the Studio mixer on the private display"]
fn ci_next_studio_full_height() {
    let app = App::start(Opts::default());
    let screen = app.fullscreen();
    let click = |id: &str| app.click(&app.by_id(id));
    let mut setup: Vec<_> = ["Kick", "Hats", "Bass", "Chords", "Lead", "Voice"]
        .iter()
        .map(|name| json!({"cmd":"add_track","name":name}))
        .collect();
    setup.push(json!({"cmd":"add_bus","name":"Echo"}));
    let created = crate::producer::submit(&app, json!(setup));
    let bass = created[2]["track"].as_u64().unwrap();
    let echo = created[6]["bus"].as_u64().unwrap();
    crate::producer::submit(
        &app,
        json!([
            {"cmd":"set_track_color","track":bass,"color":7},
            {"cmd":"set_send","track":bass,"bus":echo,"level":0.5},
            {"cmd":"add_insert","strip":{"kind":"bus","bus":echo},"plugin":"clap:kapellmeister.test.delay"}
        ]),
    );
    click(&format!("track.{bass}.select"));
    let divider = app.by_id("panel.detail.resize");
    let (_, original) = divider.center().unwrap();
    app.drag(&divider, 0.0, 130.0);
    let saved = app.until("expanded Detail divider", 5.0, |a| {
        let (_, y) = a.tree().by_id("panel.detail.resize")?.center()?;
        (y > original + 100.0).then_some(y)
    });
    click("view.studio");
    app.until("Studio occupies the space reserved for Detail", 5.0, |a| {
        let tree = a.tree();
        let toggle = tree.by_id("layout.panel.detail")?;
        (tree.by_id("view.studio")?.toggled == Some(true)
            && toggle.disabled
            && toggle.toggled == Some(true)
            && tree.by_id("panel.detail.resize").is_none()
            && tree.by_id("browser.folded.instruments").is_some()
            && tree.by_id("band.folded.Producer").is_some())
        .then_some(())
    });
    click("studio.mixer");
    let bottom = app.by_id("mixer.master.insert.add");
    let [_, top, _, end] = bottom.bounds.unwrap();
    assert!(
        top > saved && end * app.tree().pixels_per_point <= f64::from(screen.1),
        "Master effect picker occupies the released workspace: {top}..{end}, divider {saved}"
    );
    app.click(&bottom);
    app.by_id("mixer.master.effect.clap:kapellmeister.test.delay");
    app.key("Escape");
    app.shot("studio-full-height");
    click("view.timeline");
    app.until("Timeline restores the same open Detail size", 5.0, |a| {
        let t = a.tree();
        let (_, y) = t.by_id("panel.detail.resize")?.center()?;
        (t.by_id("view.timeline")?.toggled == Some(true)
            && t.by_id("layout.panel.detail")?.toggled == Some(true)
            && (y - saved).abs() <= 1.0)
            .then_some(())
    });
    click("layout.panel.detail");
    click("view.studio");
    app.by_id("studio.mixer");
    click("view.scenes");
    app.until(
        "a closed Detail stays closed on return to Scenes",
        5.0,
        |a| {
            let t = a.tree();
            (t.by_id("view.scenes")?.toggled == Some(true)
                && t.by_id("layout.panel.detail")?.toggled == Some(false)
                && t.by_id("panel.detail.resize").is_none())
            .then_some(())
        },
    );
}

#[test]
#[ignore = "holds MIDI routing cells on the private display"]
fn ci_next_studio_held_route() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    assert_eq!(app.get("/api/midi/routes").1["ports"], json!([]));
    let submit = |cmds| crate::producer::submit(&app, cmds);
    let tracks = submit(json!([
        {"cmd":"add_track","name":"Organ"},
        {"cmd":"add_track","name":"Bass"}
    ]));
    let add = |index: usize| {
        json!({
            "cmd":"add_route", "from":{"kind":"port","name":"Keys"},
            "to":{"kind":"track","track":tracks[index]["track"]}
        })
    };
    // Keep this source row in place even when the Bass cell is empty.
    submit(json!([add(0)]));
    let cell = format!(r#"route.port "Keys".track {}"#, tracks[1]["track"]);
    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("studio.routing"));
    let routes = || app.get("/api/project").1["project"]["routes"].clone();
    for action in ["Add route", "Remove enabled route"] {
        let held = app.by_id(&cell);
        assert!(held.name().unwrap().starts_with(action));
        let mut replacement = None;
        app.drag_then(&held, 0., 0., || {
            let mut cmds = Vec::new();
            if action == "Remove enabled route" {
                cmds.push(json!({"cmd":"remove_route","route":routes()[1]["id"]}));
            }
            cmds.push(add(1));
            let id = submit(json!(cmds))[0]["route"].as_u64().unwrap();
            app.until("new route in the held cell", 5., |app| {
                let tree = app.tree();
                tree.by_id(&format!("route.{id}.enabled"))?;
                let current = tree.by_id(&cell)?;
                (current.name()?.starts_with("Remove enabled route")
                    && current.bounds == held.bounds)
                    .then_some(())
            });
            replacement = Some(routes());
        });
        // A subsequent transaction also waits for any command from the release.
        submit(json!([{"cmd":"set_tempo","bpm":131}]));
        assert_eq!(routes(), replacement.unwrap(), "held {action}");
    }
    app.click(&app.by_id(&cell));
    app.until("fresh click removes the new route", 5., |_| {
        (routes().as_array()?.len() == 1).then_some(())
    });
    graphical_rules(&app, routes()[0]["id"].as_u64().unwrap());
}

fn graphical_rules(app: &App, route: u64) {
    let id = format!("route.{route}.rules");
    let click = |suffix: &str| app.click(&app.by_id(&format!("{id}{suffix}")));
    click("");
    click(".add");
    click(".0.kind");
    click(".0.kind.0");
    app.key("Escape");
    click(".0.channel");
    click(".0.channel.0");
    app.key("Escape");
    click(".0.when");
    click(".0.when.Key");
    // Inserting a condition moves the Add action button to the right.
    app.by_id(&format!("{id}.0.match.Key"));
    click(".0.then");
    click(".0.then.Transpose");
    app.by_id(&format!("{id}.0.action.0"));
    click(".0.then");
    click(".0.then.Velocity");
    click(".0.action.1");
    let curve = app.by_id(&format!("{id}.0.action.1.curve"));
    app.drag(&curve, 0., -18.);
    app.shot("studio-velocity");
    app.key("Escape");
    click(".add");
    click(".1.then");
    click(".1.then.Drop");
    app.by_id(&format!("{id}.1.action.0"));
    let grip = |i| app.by_id(&format!("{id}.{i}.grip"));
    let (a, b) = (grip(0), grip(1));
    app.drag(&b, 0., a.center().unwrap().1 - b.center().unwrap().1);
    app.until("reordered the draft", 5., |app| {
        (app.tree().by_id(&format!("{id}.0.action.0"))?.name()? == "Drop").then_some(())
    });
    let saved = || app.get("/api/project").1["project"]["routes"][0]["rules"].clone();
    assert_eq!(saved(), json!([]));
    click(".apply");
    let rules = app.until("both rules applied", 5., |_| {
        let rules = saved();
        (rules.as_array()?.len() == 2).then_some(rules)
    });
    assert_eq!(rules[0]["then"][0]["action"], "drop");
    assert_eq!(rules[1]["when"]["kinds"], json!(["note"]));
    assert_eq!(rules[1]["when"]["channels"], json!([0]));
    assert_eq!(rules[1]["when"]["keys"], json!({"lo":0,"hi":127}));
    assert_eq!(rules[1]["then"][0]["semitones"], 12);
    assert!(rules[1]["then"][1]["gamma"].as_f64().unwrap() < 1.);
    app.until("route row shows the applied rules", 5., |app| {
        (app.tree().by_id(&id)?.name()? == "Rules (2)").then_some(())
    });
    app.key("ctrl+z");
    app.until("route row reflects Undo", 5., |app| {
        (app.tree().by_id(&id)?.name()? == "Rules (0)").then_some(())
    });
    assert_eq!(saved(), json!([]));
    click("");
    click(".add");
    click(".0.then");
    click(".0.then.Drop");
    app.by_id(&format!("{id}.0.action.0"));
    app.drag_then(&app.by_id(&format!("{id}.apply")), 0., 0., || {
        let (code, reply) = app.post("/api/cmd", json!({
            "cmd":"set_route", "route":route, "rules":[{"when":{}, "then":[{"action":"transpose","semitones":7}]}]
        }));
        assert_eq!(code, 200, "{reply}");
        app.until("a stale rule editor closes", 5., |app| {
            app.tree().by_id(&format!("{id}.apply")).is_none().then_some(())
        });
    });
    assert_eq!(saved()[0]["then"][0]["semitones"], 7);
    // A replacement may be published while the window still paints the previous
    // rule target. Give the import a distinct count so each wait observes its own row.
    app.until("the replacement rule is displayed", 5., |app| {
        (app.tree().by_id(&id)?.name()? == "Rules (1)").then_some(())
    });
    let extreme = json!([
        {"when":{}, "then":[
            {"action":"transpose","semitones":-128},
            {"action":"velocity","min":1,"max":127,"gamma":500.0}
        ]},
        {"when":{}, "then":[{"action":"velocity","min":1,"max":127,"gamma":0.001}]}
    ]);
    crate::producer::submit(
        app,
        json!([{"cmd":"set_route","route":route,"rules":extreme}]),
    );
    let before = saved();
    app.until("both imported rules are displayed", 5., |app| {
        (app.tree().by_id(&id)?.name()? == "Rules (2)").then_some(())
    });
    click("");
    for (row, i, field) in [(0, 0, "transpose"), (0, 1, "gamma"), (1, 0, "gamma")] {
        let chip = format!(".{row}.action.{i}");
        click(&chip);
        let popup = format!("{id}{chip}.{field}");
        app.by_id(&popup);
        app.key("Escape");
        app.until("action popup closed", 5., |app| {
            app.tree().by_id(&popup).is_none().then_some(())
        });
    }
    click(".apply");
    crate::producer::submit(app, json!([{"cmd":"set_tempo","bpm":132}]));
    assert_eq!(
        saved(),
        before,
        "inspecting a valid action changed its value"
    );
    app.resize(800, 500);
    app.shot("studio-routing-minimum");
}

#[test]
#[ignore = "drives Studio on a virtual display: scripts/acceptance.sh"]
fn ci_next_studio_routes_and_devices() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    let track = add_sine_track(&app);
    let (status, reply) = app.post("/api/cmd", json!({
        "cmd":"add_route","from":{"kind":"port","name":"Missing Studio keys"},"to":{"kind":"track","track":track}
    }));
    assert_eq!(status, 200, "{reply}");
    let route = app.get("/api/project").1["project"]["routes"][0]["id"]
        .as_u64()
        .unwrap();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.studio");
    for (column, label) in [
        ("time", "Time (s)"),
        ("direction", "Direction"),
        ("port", "Port / track"),
        ("message", "Message"),
    ] {
        assert_eq!(
            app.by_id(&format!("monitor.events.{column}")).name(),
            Some(label)
        );
    }
    click("monitor.pause");
    app.until("monitor paused", 5.0, |app| {
        (app.tree().by_id("monitor.pause")?.name()? == "Resume").then_some(())
    });
    assert!(start_capture(&app).ends_with(".jsonl"));
    stop_capture(&app);
    app.shot("studio-monitor");

    click("studio.routing");
    click("studio.track-output");
    click("studio.track-output.port");
    app.type_text("Studio offline destination");
    let channel = app.by_id("studio.track-output.channel");
    app.click(&channel);
    app.key("ctrl+a");
    app.type_text("7");
    app.key("Return");
    let disconnect = "studio.track-output.clear";
    assert!(
        app.by_id(disconnect).disabled,
        "the track has no output yet"
    );
    click("studio.track-output.apply");
    app.until("track output and channel saved", 5.0, |app| {
        let current = app.get("/api/project").1;
        let track = current["project"]["tracks"]
            .as_array()?
            .iter()
            .find(|t| t["id"] == track)?;
        (track["midi_out"] == json!({"port":"Studio offline destination","channel":6}))
            .then_some(())
    });
    // The conductor publishes the assignment before Studio draws its enabled button.
    let clear = app.until(
        "Disconnect enabled for the saved track output",
        10.0,
        |app| {
            app.tree()
                .by_id(disconnect)
                .filter(|node| !node.disabled && node.bounds.is_some())
                .cloned()
        },
    );
    app.click(&clear);
    app.until("track output disconnected", 5.0, |app| {
        let current = app.get("/api/project").1;
        let track = current["project"]["tracks"]
            .as_array()?
            .iter()
            .find(|t| t["id"] == track)?;
        track["midi_out"].is_null().then_some(())
    });
    click("studio.track-output");
    // The first field disappears when the drawer stops laying out its body.
    app.until("track output drawer closed", 5.0, |app| {
        app.tree()
            .by_id("studio.track-output.track")
            .is_none()
            .then_some(())
    });
    let switch = format!("route.{route}.enabled");
    let status = format!("route.{route}.status");
    let rules = format!("route.{route}.rules");
    let cell = format!(r#"route.port "Missing Studio keys".track {track}"#);
    let enabled = app.by_id(&cell);
    assert!(enabled.name().unwrap().starts_with("Remove enabled route"));
    click(&switch);
    app.until("project route disabled", 5.0, |app| {
        (app.get("/api/project").1["project"]["routes"][0]["enabled"] == false).then_some(())
    });
    // The MIDI router reports its status independently of the project. Its
    // shorter "off" label moves the Rules button within the same row.
    let rules = app.until("disabled route reaches the window", 10.0, |app| {
        let tree = app.tree();
        if tree.by_id(&switch)?.name()? != "On"
            || tree.by_id(&status)?.name()? != "off"
            || !tree
                .by_id(&cell)?
                .name()?
                .starts_with("Remove disabled route")
        {
            return None;
        }
        tree.by_id(&rules).cloned()
    });
    app.click(&rules);
    click(&format!("route.{route}.rules.menu"));
    click(&format!("route.{route}.rules.mode"));
    let editor = format!("route.{route}.rules.json");
    click(&editor);
    app.key("ctrl+a");
    app.type_text(r#"[{"when":{"channels":[16]},"then":[]}]"#);
    click(&format!("route.{route}.rules.apply"));
    assert!(
        app.by_id(&format!("route.{route}.rules.error"))
            .name()
            .unwrap()
            .contains("channel")
    );
    assert_eq!(
        app.get("/api/project").1["project"]["routes"][0]["rules"],
        json!([])
    );
    app.shot("studio-routing");

    click("studio.devices");
    app.by_id("studio.clock.input");
    app.by_id("studio.clock.output");
    app.by_id("studio.profiles.reload");
    app.by_id("studio.learn.parameter");
    app.by_id("studio.learn.start");
    app.shot("studio-devices");

    click("engine.status");
    let playing = app.by_id("studio.audio.playing");
    let engine = app.get("/api/engine").1;
    let rate = engine["audio"]["sample_rate"].as_u64().unwrap();
    let frames = engine["audio"]["frames"]
        .as_u64()
        .map_or_else(|| "auto".into(), |n| n.to_string());
    let expected = format!("{rate} Hz · {frames} frames");
    assert!(playing.name().unwrap().contains(&expected), "{playing:?}");
    app.until("outputs enumerated", 10.0, |app| {
        (!app.tree().by_id("studio.audio.output")?.disabled).then_some(())
    });
    // Select the very same private PulseAudio output the harness opened.
    let device = engine["audio"]["device"]["id"].as_str().unwrap();
    let output = format!("studio.audio.output.{device}");
    click("studio.audio.output");
    assert_eq!(app.by_id("studio.audio.output.default").toggled, Some(true));
    assert_eq!(app.by_id(&output).toggled, Some(false));
    click(&output);
    app.until(
        "named output selected instead of the default",
        10.0,
        |app| {
            let tree = app.tree();
            let choice = tree.by_id("studio.audio.output")?;
            (!choice.disabled && choice.name()? == engine["audio"]["device"]["name"].as_str()?)
                .then_some(())
        },
    );
    click("studio.audio.apply");
    app.until("selected private audio output saved", 10.0, |app| {
        let bytes = std::fs::read(app.dir.join("data/settings.json")).ok()?;
        let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        (settings["audio_device"] == device).then_some(())
    });
    app.until(
        "Studio finished applying the preferred device",
        5.0,
        |app| {
            let tree = app.tree();
            (!tree.by_id("studio.audio.apply")?.disabled
                && tree.by_id("studio.audio.auto-frames")?.toggled == Some(true))
            .then_some(())
        },
    );
    let (status, reply) = app.post("/api/audio/device", json!({"device":device, "frames":256}));
    assert_eq!(status, 200, "{reply}");
    app.until(
        "Studio follows the externally selected buffer",
        5.0,
        |app| {
            let tree = app.tree();
            (tree.by_id("studio.audio.auto-frames")?.toggled == Some(false)
                && tree.by_id("studio.audio.frames")?.name()? == "256 frames")
                .then_some(())
        },
    );
    click("studio.audio.output");
    assert_eq!(app.by_id(&output).toggled, Some(true));
    assert_eq!(
        app.by_id("studio.audio.output.default").toggled,
        Some(false)
    );
    click("studio.audio.output.default");
    app.until(
        "System default selected with the existing buffer",
        5.0,
        |app| {
            let t = app.tree();
            (!t.by_id("studio.audio.output")?.disabled
                && t.by_id("studio.audio.output")?.name()? == "System default"
                && t.by_id("studio.audio.frames")?.name()? == "256 frames")
                .then_some(())
        },
    );
    click("studio.audio.apply");
    app.until(
        "applied System default with the 256-frame buffer preserved",
        10.0,
        |app| {
            let bytes = std::fs::read(app.dir.join("data/settings.json")).ok()?;
            let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let t = app.tree();
            (settings.get("audio_device")?.is_null()
                && settings["frames"] == 256
                && !t.by_id("studio.audio.apply")?.disabled
                && t.by_id("studio.audio.output")?.name()? == "System default"
                && t.by_id("studio.audio.playing")?
                    .name()?
                    .contains("256 frames"))
            .then_some(())
        },
    );
    app.by_id("studio.audio.load");
    app.by_id("studio.audio.parallel");
    app.by_id("studio.audio.rescan");
    app.by_id(&format!("studio.audio.rate.{rate}"));
    app.shot("studio-audio");
    app.resize(800, 500);
    app.shot("studio-audio-minimum");
    click("studio.monitor");
    let pause = app.until("monitor controls fit the minimum window", 5., |a| {
        let t = a.tree();
        for id in [
            "studio.monitor",
            "studio.routing",
            "studio.devices",
            "studio.audio",
            "studio.mixer",
            "monitor.pause",
            "monitor.capture",
            "monitor.clear",
            "midi.panic",
            "monitor.filter.direction.in",
            "monitor.filter.more",
            "monitor.events.message",
            "monitor.details",
        ] {
            if !a.client_contains(t.by_id(id)?.bounds?, t.pixels_per_point) {
                return None;
            }
        }
        let pause = t.by_id("monitor.pause")?;
        (pause.name()? == "Resume").then(|| pause.clone())
    });
    app.click(&pause);
    app.until("monitor resumed in the minimum window", 5., |a| {
        (a.tree().by_id("monitor.pause")?.name()? == "Pause").then_some(())
    });
    app.shot("studio-monitor-minimum");
    click("monitor.details");
    app.by_id("midi.record-arm");
}

fn add_sine_track(app: &App) -> u64 {
    let (status, reply) = app.post("/api/cmd", json!({"cmd":"add_track","name":"Studio keys"}));
    assert_eq!(status, 200, "{reply}");
    let track = reply["created"][0]["track"].as_u64().unwrap();
    let (status, reply) = app.post(
        "/api/cmd",
        json!({
            "cmd":"set_instrument","track":track,"plugin":SINE
        }),
    );
    assert_eq!(status, 200, "{reply}");
    track
}

#[test]
#[ignore = "requires the ALSA sequencer, a virtual display and private audio"]
fn local_next_studio_learns_one_controller() {
    let other = Keyboard::open();
    let keyboard = Keyboard::open();
    let app = App::start(Opts {
        midi_input: Some(keyboard.addr),
        ..Opts::default()
    });
    let track = add_sine_track(&app);
    let (client, source) = app.until("test keyboard listed in the app", 10.0, |app| {
        let routes = app.get("/api/midi/routes").1;
        let client = i32::try_from(routes["client"].as_i64()?).ok()?;
        let source = routes["ports"].as_array()?.iter().find(|port| {
            port["client"] == keyboard.addr.client && port["port"] == keyboard.addr.port
        })?;
        // Check before starting Learn so even a broken input filter cannot
        // subscribe the test process to an unrelated controller.
        assert!(source["input"].as_bool()?);
        assert!(
            routes["ports"].as_array()?.iter().all(|port| {
                port["input"] != true
                    || (port["client"] == keyboard.addr.client
                        && port["port"] == keyboard.addr.port)
            }),
            "another MIDI input is visible to Learn"
        );
        Some((client, source["name"].as_str()?.to_owned()))
    });
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.studio");
    click("studio.devices");
    click("studio.learn.parameter");
    click("studio.learn.parameter.instrument.2");

    let project = || app.get("/api/project").1["project"].clone();
    let before = project();
    assert!(before["bindings"].as_array().is_none_or(Vec::is_empty));
    click("studio.learn.start");
    let dest = app.until("learning subscribed to our keyboard", 5.0, |_| {
        keyboard.subscriber(client)
    });
    assert!(other.subscriber(client).is_none());
    click("studio.learn.cancel");
    app.by_id("studio.learn.start");

    // Keep the numeric input port from the app's subscription. After cancellation
    // the app may unsubscribe, but the control must still arrive to prove it is ignored.
    let send = |channel, controller, value| {
        keyboard.control_to(dest, channel, controller, value);
        let message =
            json!({"type":"control","channel":channel,"controller":controller,"value":value});
        app.until("control from our keyboard in the monitor", 5.0, |app| {
            app.get("/api/midi/monitor?since=0")
                .1
                .as_array()?
                .iter()
                .any(|e| {
                    e["client"] == keyboard.addr.client
                        && e["port"] == keyboard.addr.port
                        && e["dir"] == "in"
                        && e["msg"] == message
                })
                .then_some(())
        });
    };
    send(4, 17, 81);
    assert_eq!(project(), before, "cancelled learning changed the project");

    click("studio.learn.start");
    app.by_id("studio.learn.cancel");
    // This addresses only our app and bypasses subscriptions. A stray
    // controller must not win the first CC, even if addressed directly.
    other.control_to(dest, 1, 21, 33);
    send(6, 74, 90);
    let monitor = app.get("/api/midi/monitor?since=0").1;
    assert!(
        monitor.as_array().unwrap().iter().all(|e| {
            e["dir"] != "in" || e["client"] != other.addr.client || e["port"] != other.addr.port
        }),
        "addressed traffic leaked from an unrelated controller"
    );
    let bindings = app.until("the controller bound to the project", 5.0, |_| {
        project()["bindings"]
            .as_array()
            .filter(|b| !b.is_empty())
            .cloned()
    });
    let [binding] = bindings.as_slice() else {
        panic!("one learned binding expected: {bindings:?}");
    };
    assert_eq!(binding["from"], json!({"kind":"port","name":source}));
    assert_eq!(
        binding["when"],
        json!({
            "channels":[6], "kinds":["control"], "controllers":{"lo":74,"hi":74},
            "keys":null, "velocities":null
        })
    );
    assert_eq!(binding["track"], track);
    assert_eq!(binding["target"], json!({"insert":null,"id":2}));
    app.by_id("studio.learn.start");

    send(2, 75, 113);
    assert_eq!(
        project()["bindings"],
        json!(bindings),
        "a second control changed the binding"
    );
    app.shot("studio-controller-learn");
}

#[test]
#[ignore = "the Studio audio settings on a private PulseAudio server"]
fn ci_next_studio_audio_preferences() {
    let app = App::start(Opts {
        private_midi: true,
        ..Opts::default()
    });
    let click = |id: &str| app.click(&app.by_id(id));
    click("engine.status");
    let running = app.get("/api/engine").1["audio"]["sample_rate"]
        .as_u64()
        .unwrap();
    let rate = if running == 44_100 { 48_000 } else { 44_100 };
    let rate_id = format!("studio.audio.rate.{rate}");
    app.until("a supported alternative sample rate", 10., |a| {
        (!a.tree().by_id(&rate_id)?.disabled).then_some(())
    });
    click(&rate_id);
    click("studio.audio.parallel");
    app.until("the sample rate and parallel choices", 5., |a| {
        let t = a.tree();
        (t.by_id(&rate_id)?.toggled == Some(true)
            && t.by_id("studio.audio.parallel")?.toggled == Some(true))
        .then_some(())
    });
    click("studio.audio.apply");
    app.until("save rate and chains for restart", 10., |a| {
        let bytes = std::fs::read(a.dir.join("data/settings.json")).ok()?;
        let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        (settings["sample_rate"] == rate
            && settings["parallel_chains"] == true
            && a.tree()
                .by_id("studio.audio.message")?
                .name()?
                .contains("next start"))
        .then_some(())
    });
    assert_eq!(app.get("/api/engine").1["audio"]["sample_rate"], running);
    // A saved rate for the next start must not defer a live buffer edit.
    let (status, response) = app.post("/api/audio/device", json!({"frames":512}));
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["switched"], "now", "{response}");
    assert_eq!(response["audio"]["sample_rate"], running);
    assert_eq!(response["audio"]["frames"], 512);
    app.until(
        "the buffer changed and the pending rate stayed selected",
        5.,
        |a| {
            let t = a.tree();
            (t.by_id(&rate_id)?.toggled == Some(true)
                && t.by_id("studio.audio.playing")?
                    .name()?
                    .contains("512 frames"))
            .then_some(())
        },
    );
    let extra = app.dir.join("extra");
    std::fs::create_dir(&extra).unwrap();
    std::fs::write(extra.join("broken.clap"), "invalid plugin").unwrap();
    click("studio.audio.add-folder");
    click("studio.audio.folder");
    app.type_text(extra.to_str().unwrap());
    click("studio.audio.save-folder");
    let remove = format!("studio.audio.forget.{}", extra.display());
    app.until("the new plugin folder is listed", 5., |a| {
        (!a.tree().by_id(&remove)?.disabled).then_some(())
    });
    click("studio.audio.rescan");
    app.until("the invalid plugin is listed as blocked", 10., |a| {
        let t = a.tree();
        (t.by_id("studio.audio.blocked")?.name()? == "1 blocked" && !t.by_id(&remove)?.disabled)
            .then_some(())
    });
    app.shot("studio-audio-preferences");
    click(&remove);
    app.until("removed just the extra scan folder", 5., |a| {
        let t = a.tree();
        (t.by_id(&remove).is_none() && !t.by_id("studio.audio.rescan")?.disabled).then_some(())
    });
    app.restart();
    assert_eq!(app.get("/api/engine").1["audio"]["sample_rate"], rate);
    click("engine.status");
    app.until("the new rate is active", 10., |a| {
        let t = a.tree();
        (t.by_id(&rate_id)?.toggled == Some(true)
            && t.by_id("studio.audio.parallel")?.toggled == Some(true)
            && t.by_id("studio.audio.playing")?
                .name()?
                .contains(&format!("{rate} Hz")))
        .then_some(())
    });
}
