use super::app::{App, Opts, SINE};
use super::keyboard::Keyboard;
use super::sound::{RATE, peak, pitch_hz};
use kapellmeister::midi::monitor::TRACK_CLIENT;
use serde_json::{Value, json};

const SURGE: &str = "clap:org.surge-synth-team.surge-xt";

#[test]
#[ignore = "requires a virtual display, private audio and the ALSA sequencer"]
fn ci_group_midi_endpoint() {
    let keyboard = Keyboard::open();
    let app = App::start(Opts {
        private_midi: true,
        midi_input: Some(keyboard.addr),
        ..Default::default()
    });
    let source=app.until("the private keyboard",5.,|app|{
        let routing=get(app,"/api/midi/routes");
        routing["ports"].as_array()?.iter().find(|p|p["client"]==keyboard.addr.client && p["port"]==keyboard.addr.port)?["name"].as_str().map(str::to_owned)
    });
    cmd(&app, json!({"cmd":"add_track","name":"Keys"}));
    cmd(&app, json!({"cmd":"add_track","name":"Drums"}));
    let to = json!({"kind":"track","track":1});
    let (status, response) = app.put(
        "/api/midi/studio",
        json!({"routes":[{"from":{"kind":"port","name":source},"to":to}]}),
    );
    assert_eq!(status, 200, "{response}");
    let dest = app.until("route to original track", 5., |app| {
        let routing = get(app, "/api/midi/routes");
        if routing["routes"][0]["live"] != true {
            return None;
        }
        keyboard.subscriber(i32::try_from(routing["client"].as_i64()?).ok()?)
    });
    keyboard.note_to(dest.client, 60, 101, 80);
    app.until("original track received the note", 5., |app| {
        (note_events(app, TRACK_CLIENT, 1, "out", 60) == note_pair(60, 101)).then_some(())
    });
    assert_eq!(app.post("/api/undo", Value::Null).0, 200);
    let group = cmd(
        &app,
        json!({"cmd":"group_tracks","name":"Drums","tracks":[0]}),
    );
    assert_eq!(group["created"][0]["track"], 1);
    cmd(&app, json!({"cmd":"arm_track","track":0,"armed":true}));
    app.until(
        "a reused group id leaves the Studio route missing",
        5.,
        |app| {
            let r = &get(app, "/api/midi/routes")["routes"][0];
            (r["live"] == false && r["missing"] == json!([to])).then_some(())
        },
    );
    let send = |track, key| {
        assert_eq!(
            app.post(
                "/api/midi/inject",
                json!({
                   "to":{"kind":"track","track":track},"messages":note_pair(key,91)
                })
            )
            .0,
            200
        );
    };
    // Missing saved destinations still reserve the source. It must not
    // fall through to the free-input arm or to the group under the same id.
    assert_eq!(
        app.post(
            "/api/midi/inject",
            json!({
                "from":{"kind":"port","name":source},"messages":note_pair(62,91)
            })
        )
        .0,
        200
    );
    send(1, 63);
    send(0, 64);
    app.until("a MIDI track still receives direct input", 5., |app| {
        (note_events(app, TRACK_CLIENT, 0, "out", 64) == note_pair(64, 91)).then_some(())
    });
    for track in [0, 1] {
        assert!(note_events(&app, TRACK_CLIENT, track, "out", 62).is_empty());
    }
    assert!(note_events(&app, TRACK_CLIENT, 1, "out", 63).is_empty());
    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("midi.record-arm"));
    app.by_id("midi.record-arm.0");
    assert!(app.tree().by_id("midi.record-arm.1").is_none());
}

#[test]
#[ignore = "requires a virtual display, private audio and the ALSA sequencer"]
fn ci_10_armed_keyboard() {
    play_and_record(Opts::default(), SINE);
}

#[test]
#[ignore = "requires the local Surge XT CLAP and the ALSA sequencer"]
fn local_10_armed_keyboard() {
    let surge = std::env::home_dir()
        .expect("home")
        .join(".clap/Surge XT.clap");
    play_and_record(
        Opts {
            plugins: vec![surge],
            ..Opts::default()
        },
        SURGE,
    );
}

fn cmd(app: &App, body: Value) -> Value {
    let (status, reply) = app.post("/api/cmd", body);
    assert_eq!(status, 200, "command refused: {reply}");
    reply
}

fn get(app: &App, path: &str) -> Value {
    let (status, reply) = app.get(path);
    assert_eq!(status, 200, "{path}: {reply}");
    reply
}

fn note_events(app: &App, client: i32, port: i32, direction: &str, pitch: u8) -> Vec<Value> {
    get(app, "/api/midi/monitor?since=0")
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["client"] == client
                && e["port"] == port
                && e["dir"] == direction
                && e["msg"]["key"] == pitch
        })
        .map(|e| e["msg"].clone())
        .collect()
}

fn note_pair(pitch: u8, velocity: u8) -> [Value; 2] {
    [
        json!({"type":"note_on","key":pitch,"velocity":velocity,"channel":0}),
        json!({"type":"note_off","key":pitch,"velocity":0,"channel":0}),
    ]
}

fn wait_for_release(app: &App, kb: &Keyboard, pitch: u8, velocity: u8) {
    app.until("note-on and release from the keyboard", 5.0, |app| {
        (note_events(app, kb.addr.client, kb.addr.port, "in", pitch) == note_pair(pitch, velocity))
            .then_some(())
    });
}

fn recorded_take(state: &Value, track: i64) -> Option<&Value> {
    let tracks = state["project"]["tracks"].as_array()?;
    let clips = tracks.iter().find(|t| t["id"] == track)?["clips"].as_array()?;
    clips.iter().find(|c| c["name"] == "Take 1")
}

fn play_and_record(opts: Opts, instrument: &str) {
    let app = App::start(opts);
    let armed = cmd(&app, json!({"cmd":"add_track","name":"Keys"}))["created"][0]["track"]
        .as_i64()
        .unwrap();
    cmd(
        &app,
        json!({"cmd":"set_instrument","track":armed,"plugin":instrument}),
    );
    app.until("instrument running", 15.0, |app| {
        get(app, "/api/engine")["strips"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| {
                s["slot"]["track"] == armed && s["plugin"] == instrument && s["state"] == "running"
            })
            .then_some(())
    });

    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("midi.record-arm"));
    app.click(&app.by_id(&format!("midi.record-arm.{armed}")));
    app.until("track armed while stopped", 5.0, |app| {
        let perf = &get(app, "/api/project")["performance"];
        (perf["record"] == armed && perf["playing"] == false).then_some(())
    });
    let keyboard = Keyboard::open();
    let routing = get(&app, "/api/midi/routes");
    assert!(routing["routes"].as_array().unwrap().is_empty());
    let receiver = i32::try_from(routing["client"].as_i64().unwrap()).unwrap();
    app.until("app subscribed to the unrouted keyboard", 5.0, |_| {
        keyboard.subscribed_by(receiver).then_some(())
    });
    let ports = get(&app, "/api/midi/routes");
    let source = ports["ports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["client"] == keyboard.addr.client && p["port"] == keyboard.addr.port)
        .expect("keyboard listed by its numeric address")["name"]
        .as_str()
        .unwrap();

    assert!(
        peak(&app.record_sink(0.25)) < 0.001,
        "expected silence before playing"
    );
    keyboard.note_to(receiver, 69, 100, 1500);
    let sound = app.record_sink(0.5);
    assert!(peak(&sound) > 0.01, "armed instrument was silent");
    let hz = pitch_hz(&sound, RATE).expect("pitch of the live A4");
    assert!((hz - 440.0).abs() < 5.0, "live A4 was {hz} Hz");
    wait_for_release(&app, &keyboard, 69, 100);

    if instrument == SURGE {
        let dest = keyboard.subscriber(receiver).expect("app input port");
        keyboard.bend_to(dest, 8191);
        keyboard.note_to(receiver, 71, 100, 1500);
        // Surge's patch bends two semitones. B4 must now sound at C#5.
        let sound = app.record_sink(0.5);
        let hz = pitch_hz(&sound[sound.len() / 2..], RATE).expect("pitch of the bent B4");
        assert!((hz - 554.37).abs() < 6.0, "bent B4 was {hz} Hz");
        wait_for_release(&app, &keyboard, 71, 100);
        keyboard.bend_to(dest, 0);
    }

    if instrument == SINE {
        app.fullscreen();
        app.click(&app.by_id("transport.count_in"));
        app.click(&app.by_id("transport.count_in.2"));
        app.until("two bars of count-in", 5., |a| {
            (a.tree().by_id("transport.count_in")?.value.as_deref() == Some("2 bars")).then_some(())
        });
    }
    app.click(&app.by_id("transport.play"));
    if instrument == SINE {
        // The key reaches the monitor but must not join the two notes in the take.
        app.by_id("transport.count_in.progress");
        keyboard.note_to(receiver, 59, 90, 120);
        wait_for_release(&app, &keyboard, 59, 90);
    }
    // The conductor can accept Play before the audio callback starts the clock.
    app.until("PLAY lit and transport past the first tick", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id("transport.play")?.toggled == Some(true)
            && tree.by_id("transport.position")?.name()? != "1.1.000")
            .then_some(())
    });
    if instrument == SINE {
        let dest = keyboard.subscriber(receiver).expect("app input port");
        keyboard.control_to(dest, 0, 7, 95);
        app.until("keyboard volume reached the live instrument", 5.0, |app| {
            let (_, params) = app.get(&format!("/api/engine/params?track={armed}"));
            let gain = params.as_array()?.iter().find(|p| p["name"] == "gain")?;
            ((gain["value"].as_f64()? - 95.0 / 127.0).abs() < 1e-6).then_some(())
        });
    }
    for (pitch, velocity) in [(61, 87), (64, 101)] {
        keyboard.note_to(receiver, pitch, velocity, 250);
        wait_for_release(&app, &keyboard, pitch, velocity);
    }
    app.click(&app.by_id("transport.stop"));
    let take = app.until("recorded take", 5.0, |app| {
        let state = get(app, "/api/project");
        if state["performance"]["playing"] != false {
            return None;
        }
        recorded_take(&state, armed).cloned()
    });
    if instrument == SINE {
        let changes = take["midi"].as_array().expect("recorded controller");
        let lane = json!({"kind":"cc","controller":7});
        let volume: Vec<_> = changes.iter().filter(|e| e["lane"] == lane).collect();
        assert_eq!(volume.len(), 1);
        assert_eq!(volume[0]["value"], 95);
        assert_eq!(volume[0]["shape"], "step");
    }
    let notes = take["notes"].as_array().expect("recorded notes");
    let played: Vec<_> = notes
        .iter()
        .map(|n| (n["pitch"].as_u64().unwrap(), n["vel"].as_u64().unwrap()))
        .collect();
    assert_eq!(played, [(61, 87), (64, 101)]);
    // At the project's 120 BPM each 250 ms note lasts 480 ticks.
    for note in notes {
        let ticks = note["len"].as_u64().unwrap();
        assert!(
            (360..=600).contains(&ticks),
            "250 ms note recorded as {ticks} ticks: {note}"
        );
    }
    assert!(notes[0]["start"].as_u64().unwrap() < notes[1]["start"].as_u64().unwrap());

    // Read the incoming rows in the real monitor. The outgoing rows name the track.
    app.click(&app.by_id("monitor.filter.direction.out"));
    app.until("incoming notes visible in the monitor", 5.0, |app| {
        let tree = app.tree();
        if tree.by_id("monitor.filter.direction.in")?.toggled != Some(true)
            || tree.by_id("monitor.filter.direction.out")?.toggled != Some(false)
        {
            return None;
        }
        let labels: Vec<_> = tree
            .nodes
            .iter()
            .filter_map(|n| n.name())
            .filter(|line| line.contains(source))
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        [
            "note on C#4 87",
            "note off C#4",
            "note on E4 101",
            "note off E4",
        ]
        .iter()
        .all(|ending| labels.iter().any(|line| line.ends_with(ending)))
        .then_some(())
    });
    app.shot("midi-monitor");

    let other = cmd(&app, json!({"cmd":"add_track","name":"Routed"}))["created"][0]["track"]
        .as_i64()
        .unwrap();
    cmd(
        &app,
        json!({"cmd":"add_route","from":{"kind":"port","name":source},"to":{"kind":"track","track":other}}),
    );
    app.until("explicit route live", 5.0, |app| {
        get(app, "/api/midi/routes")["routes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["live"] == true && r["to"]["track"] == other)
            .then_some(())
    });
    assert_eq!(get(&app, "/api/project")["performance"]["record"], armed);
    keyboard.note_to(receiver, 72, 91, 250);
    wait_for_release(&app, &keyboard, 72, 91);
    app.until("release on explicit destination", 5.0, |app| {
        (note_events(app, TRACK_CLIENT, other as i32, "out", 72) == note_pair(72, 91)).then_some(())
    });
    assert!(note_events(&app, TRACK_CLIENT, armed as i32, "out", 72).is_empty());
}

fn armed_scene(opts: Opts) -> App {
    let app = App::start(opts);
    app.fullscreen();
    cmd(
        &app,
        json!({"cmds":[
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_track","name":"Voice"},
            {"cmd":"add_scene","name":"Build"}
        ]}),
    );
    let click = |id: &str| app.click(&app.by_id(id));
    let selected = |id: &str| {
        app.until(id, 5., |a| {
            (a.tree().by_id(id)?.toggled == Some(true)).then_some(())
        })
    };
    app.mixer();
    click("scenes.cell.2.1.select");
    selected("scenes.cell.2.1.select");
    app.key("shift+F9");
    app.by_id("transport.record_arm");
    assert_eq!(get(&app, "/api/project")["performance"]["playing"], false);
    app.shot("record-no-arms");
    click("transport.record_arm");
    selected("mixer.track.1.arm");
    click("mixer.track.0.arm");
    selected("mixer.track.0.arm");
    app
}

#[test]
#[ignore = "requires a virtual display and private audio"]
fn ci_scene_record_controls() {
    let app = armed_scene(Opts {
        private_midi: true,
        ..Opts::default()
    });
    app.key("shift+F9");
    app.until("both empty slots recording", 5., |a| {
        let tree = a.tree();
        for track in 0..2 {
            if tree
                .by_id(&format!("scenes.cell.2.{track}.recording"))?
                .name()?
                != "Recording"
            {
                return None;
            }
        }
        Some(())
    });
    app.key("shift+F9");
    app.until(
        "empty take ends without stopping playback or making clips",
        5.,
        |a| {
            let s = get(a, "/api/project");
            let p = &s["performance"];
            (p["playing"] == true
                && p["scene_pass"].is_null()
                && p["arming"]["tracks"] == json!([0, 1])
                && s["project"]["scenes"][0]["clips"].as_object()?.is_empty())
            .then_some(())
        },
    );
    app.click(&app.by_id("transport.stop"));
}

#[test]
#[ignore = "requires a virtual display, private audio and the ALSA sequencer"]
fn ci_record_scene_slots() {
    let app = armed_scene(Opts::default());
    let keyboard = Keyboard::open();
    let click = |id: &str| app.click(&app.by_id(id));
    let selected = |id: &str| {
        app.until(id, 5., |a| {
            (a.tree().by_id(id)?.toggled == Some(true)).then_some(())
        })
    };
    let receiver =
        i32::try_from(get(&app, "/api/midi/routes")["client"].as_i64().unwrap()).unwrap();
    let source = app.until("keyboard input ready", 5., |app| {
        if !keyboard.subscribed_by(receiver) {
            return None;
        }
        let ports = get(app, "/api/midi/routes");
        let p = ports["ports"]
            .as_array()?
            .iter()
            .find(|p| p["client"] == keyboard.addr.client && p["port"] == keyboard.addr.port)?;
        Some(p["name"].as_str()?.to_owned())
    });
    click("transport.record_settings");
    click("record.grid.240");
    selected("record.grid.240");
    click("record.input.1");
    click(&format!("record.source.1.{source}"));
    app.until("one named input and one free", 5., |a| {
        let state = get(a, "/api/project");
        let armed = &state["performance"]["arming"];
        (armed["inputs"]["1"]["name"] == source
            && armed["inputs"]["0"].is_null()
            && armed["tracks"] == json!([0, 1]))
        .then_some(())
    });
    app.shot("record-inputs");
    app.key("shift+F9");
    selected("record.grid.240");
    assert_eq!(
        get(&app, "/api/project")["performance"]["playing"],
        false,
        "shortcut started a take while changing inputs"
    );
    app.key("Escape");
    click("transport.count_in");
    click("transport.count_in.1");
    app.until("one bar before recording", 5., |a| {
        (a.tree().by_id("transport.count_in")?.value.as_deref() == Some("1 bar")).then_some(())
    });
    app.key("shift+F9");
    app.until("both cells count with the transport", 5., |a| {
        let tree = a.tree();
        tree.by_id("transport.count_in.progress")?;
        for track in 0..2 {
            if tree
                .by_id(&format!("scenes.cell.2.{track}.recording"))?
                .name()?
                != "Count-in"
            {
                return None;
            }
        }
        Some(())
    });
    keyboard.note_to(receiver, 59, 90, 120);
    wait_for_release(&app, &keyboard, 59, 90);
    app.shot("record-count-in");
    app.until("cells recording after the count", 5., |a| {
        let t = a.tree();
        (t.by_id("scenes.cell.2.1.recording")?.name()? == "Recording"
            && t.by_id("transport.position")?.name()? != "1.1.000")
            .then_some(())
    });
    keyboard.bend_to(keyboard.subscriber(receiver).unwrap(), 1234);
    for pitch in [61, 64] {
        keyboard.note_to(receiver, pitch, 91, 150);
        wait_for_release(&app, &keyboard, pitch, 91);
    }
    app.until("two notes drawn in each cell", 5., |a| {
        let t = a.tree();
        for track in 0..2 {
            if t.by_id(&format!("scenes.cell.2.{track}.recording"))?
                .value
                .as_deref()?
                != "2 notes"
            {
                return None;
            }
        }
        Some(())
    });
    app.shot("record-notes");
    cmd(&app, json!({"cmd":"add_track","name":"Chords"}));
    click("transport.stop");
    let recorded = app.until("both takes assigned", 5., |a| {
        let s = get(a, "/api/project");
        (s["performance"]["playing"] == false
            && s["project"]["scenes"][0]["clips"].as_object()?.len() == 2)
            .then_some(s)
    });
    for track in 0..2 {
        let clip = recorded_take(&recorded, track).unwrap();
        assert_eq!(
            recorded["project"]["scenes"][0]["clips"][track.to_string()],
            clip["id"]
        );
        assert_eq!(clip["midi"][0]["value"], 1234);
        let notes = clip["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 2);
        for (note, key) in notes.iter().zip([61, 64]) {
            assert_eq!(note["pitch"], key);
            assert_eq!(note["start"].as_u64().unwrap() % 240, 0);
        }
    }
    app.key("ctrl+z");
    app.until(
        "one Undo removes both takes, keeping the other edit and arms",
        5.,
        |a| {
            let s = get(a, "/api/project");
            (s["project"]["tracks"][2]["name"] == "Chords"
                && s["performance"]["arming"]["tracks"] == json!([0, 1])
                && (0..2).all(|i| recorded_take(&s, i).is_none()))
            .then_some(())
        },
    );
    app.key("ctrl+shift+z");
    app.until("Redo restores both cells", 5., |a| {
        let s = get(a, "/api/project");
        (s["project"]["scenes"] == recorded["project"]["scenes"]
            && s["project"]["tracks"] == recorded["project"]["tracks"])
            .then_some(())
    });
    app.resize(800, 500);
    click("transport.record_settings");
    selected("record.grid.240");
    click("record.replace");
    selected("record.replace");
    app.shot("record-settings-small");
}

fn armed_timeline(opts: Opts) -> App {
    let app = armed_scene(opts);
    app.key("ctrl+alt+m");
    app.until("mixer closed", 5., |a| {
        a.tree().by_id("panel.mixer.resize").is_none().then_some(())
    });
    app.click(&app.by_id("view.timeline"));
    assert!(app.by_id("timeline.punch.in").disabled);
    cmd(
        &app,
        json!({"cmd":"set_loop_region","region":{"start":3840,"end":7680}}),
    );
    app.until("loop enabled", 5., |a| {
        (a.tree().by_id("timeline.loop.enabled")?.toggled == Some(true)).then_some(())
    });
    for id in ["timeline.punch.in", "timeline.punch.out"] {
        app.click(&app.by_id(id));
        app.until(id, 5., |a| {
            (a.tree().by_id(id)?.toggled == Some(true)).then_some(())
        });
    }
    app
}

#[test]
#[ignore = "requires a virtual display and private audio"]
fn ci_timeline_punch() {
    let app = armed_timeline(Opts {
        private_midi: true,
        ..Default::default()
    });
    app.resize(800, 500);
    app.click(&app.by_id("timeline.loop.enabled"));
    app.until("brace ready for one pass", 5., |a| {
        (a.tree().by_id("timeline.loop.enabled")?.toggled == Some(false)).then_some(())
    });
    app.key("shift+F9");
    app.until("punch waits for the brace", 5., |a| {
        let t = a.tree();
        (t.by_id("timeline.record.0.1")?.name()? == "Waiting for punch"
            && t.by_id("timeline.punch.in")?.disabled
            && t.by_id("transport.record_timeline")?.toggled == Some(true)
            && t.by_id("transport.record_scene")?.disabled)
            .then_some(())
    });
    app.shot("punch-small");
    app.until("punch started", 6., |a| {
        (a.tree().by_id("timeline.record.0.1")?.name()? == "Take 1 · Recording").then_some(())
    });
    app.until("punch-out ends recording and playback continues", 6., |a| {
        let state = get(a, "/api/project");
        (state["performance"]["playing"] == true
            && state["performance"]["timeline_pass"].is_null()
            && recorded_take(&state, 0).is_none()
            && !a.tree().by_id("timeline.punch.out")?.disabled)
            .then_some(())
    });
    app.click(&app.by_id("transport.stop"));
}

#[test]
#[ignore = "requires a virtual display, private audio and the ALSA sequencer"]
fn ci_record_timeline_takes() {
    let app = armed_timeline(Opts::default());
    let keys = Keyboard::open();
    let receiver =
        i32::try_from(get(&app, "/api/midi/routes")["client"].as_i64().unwrap()).unwrap();
    app.until("connected keyboard", 5., |_| {
        keys.subscribed_by(receiver).then_some(())
    });
    app.click(&app.by_id("transport.record_timeline"));
    let play = |key| {
        keys.note_to(receiver, key, 91, 160);
        wait_for_release(&app, &keys, key, 91);
    };
    app.by_id("timeline.record.0.1");
    play(55);
    for (n, key) in [(1, 60), (2, 64), (3, 67)] {
        let name = format!("Take {n} · Recording");
        app.until(&name, 6., |a| {
            let tree = a.tree();
            for track in 0..2 {
                if tree
                    .by_id(&format!("timeline.record.{track}.{n}"))?
                    .name()?
                    != name
                {
                    return None;
                }
            }
            Some(())
        });
        play(key);
    }
    let position = app.by_id("transport.position");
    assert!(
        position.name().unwrap().starts_with("2."),
        "clock should follow the loop, got {:?}",
        position.name()
    );
    app.shot("timeline-recording");
    app.click(&app.by_id("transport.stop"));
    let recorded = app.until("both tracks have three takes", 5., |a| {
        let s = get(a, "/api/project");
        for t in 0..2 {
            if recorded_take(&s, t)?["comp"]["takes"].as_array()?.len() != 3 {
                return None;
            }
        }
        Some(s)
    });
    for t in 0..2 {
        let clip = recorded_take(&recorded, t).unwrap();
        assert_eq!(clip["len"], 3840);
        let placement = &recorded["project"]["tracks"][t as usize]["timeline"][0];
        assert_eq!(placement["start"], 3840);
        assert_eq!(placement["clip"], clip["id"]);
        for (i, key) in [60, 64, 67].into_iter().enumerate() {
            let notes = clip["comp"]["takes"][i]["notes"].as_array().unwrap();
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0]["pitch"], key);
        }
        assert_eq!(clip["notes"][0]["pitch"], 67);
    }
    let unchanged =
        |a: &App| get(a, "/api/project")["project"]["tracks"] == recorded["project"]["tracks"];
    app.key("ctrl+z");
    app.until("one Undo removes both tracks' recordings", 5., |a| {
        let s = get(a, "/api/project");
        (0..2)
            .all(|t| {
                recorded_take(&s, t).is_none()
                    && s["project"]["tracks"][t as usize]["timeline"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
            })
            .then_some(())
    });
    app.key("ctrl+shift+z");
    app.until("Redo restores all passes", 5., |a| {
        unchanged(a).then_some(())
    });
    let clip = recorded_take(&recorded, 0).unwrap()["id"].as_u64().unwrap();
    let mut node = app.by_id(&format!("timeline.comp.{clip}.take.1"));
    let [left, top, right, bottom] = node.bounds.unwrap();
    let x = left + (right - left) * 0.1;
    node.bounds = Some([x, top, x, bottom]);
    app.drag(&node, 0.8 * (right - left), 0.);
    let assembled = app.until(
        "listen to the first pass on Keys and the last on Voice",
        5.,
        |a| {
            let s = get(a, "/api/project");
            (recorded_take(&s, 0)?["notes"][0]["pitch"] == 60
                && recorded_take(&s, 1)?["notes"][0]["pitch"] == 67)
                .then_some(s)
        },
    );
    app.key("ctrl+z");
    app.until("Undo restores the newest take", 5., |a| {
        unchanged(a).then_some(())
    });
    app.key("ctrl+shift+z");
    let matches =
        |a: &App| get(a, "/api/project")["project"]["tracks"] == assembled["project"]["tracks"];
    app.until("Redo restores the comp", 5., |a| matches(a).then_some(()));
    let (status, reply) = app.post("/api/projects/checkpoint", json!({"name":"Both parts"}));
    assert_eq!(status, 200, "{reply}");
    app.restart();
    assert!(matches(&app), "reopened notes, passes, picks and placement");
}

#[test]
#[ignore = "requires a virtual display, private audio and the ALSA sequencer"]
fn ci_audio_and_midi_scene() {
    use super::sound;
    let keyboard = Keyboard::open();
    let app = App::start(Opts {
        private_midi: true,
        midi_input: Some(keyboard.addr),
        ..Default::default()
    });
    app.fullscreen();
    cmd(
        &app,
        json!({"cmds":[
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_audio_track","name":"Voice"},
            {"cmd":"add_scene","name":"Verse"}
        ]}),
    );
    cmd(
        &app,
        json!({"cmd":"set_audio_input","track":1,"input":{"device":"alsa:pulse","channel":1}}),
    );
    for track in 0..2 {
        cmd(&app, json!({"cmd":"arm_track","track":track,"armed":true}));
    }
    let receiver =
        i32::try_from(get(&app, "/api/midi/routes")["client"].as_i64().unwrap()).unwrap();
    app.until("microphone and keyboard connected", 5., |a| {
        (a.has_microphone_stream() && keyboard.subscribed_by(receiver)).then_some(())
    });
    let click = |id: &str| app.click(&app.by_id(id));
    click("scenes.cell.2.1.select");
    click("transport.count_in");
    click("transport.count_in.1");
    app.until("one bar before recording", 5., |a| {
        (a.tree().by_id("transport.count_in")?.value.as_deref() == Some("1 bar")).then_some(())
    });
    app.key("shift+F9");
    app.by_id("transport.count_in.progress");
    keyboard.note_to(receiver, 59, 90, 120);
    app.speak(&sound::sine(220., 0.4));
    app.until("both cells recording", 5., |a| {
        let t = a.tree();
        (t.by_id("scenes.cell.2.0.recording")?.name()? == "Recording"
            && t.by_id("scenes.cell.2.1.recording")?.name()? == "Recording")
            .then_some(())
    });
    keyboard.note_to(receiver, 64, 96, 180);
    app.speak(&sound::sine(440., 0.55));
    app.until("waveform beside recorded notes", 5., |a| {
        let t = a.tree();
        (t.by_id("scenes.cell.2.0.recording")?.value.as_deref() == Some("1 notes")
            && t.by_id("scenes.cell.2.1.recording")?.value.as_deref() == Some("Audio signal"))
        .then_some(())
    });
    app.shot("microphone-keys");
    click("transport.stop");
    let tracks = |a: &App| get(a, "/api/project")["project"]["tracks"].clone();
    let recorded = app.until("both cells landed", 8., |a| {
        let t = tracks(a);
        t[0]["clips"][0]["notes"].as_array()?;
        t[1]["clips"][0]["audio"]["media"]["sha256"].as_str()?;
        Some(t)
    });
    let notes = recorded[0]["clips"][0]["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["pitch"], 64);
    assert_eq!(
        recorded[0]["clips"][0]["len"],
        recorded[1]["clips"][0]["len"]
    );
    app.key("ctrl+z");
    app.until("one Undo removes both cells", 5., |a| {
        let t = tracks(a);
        (0..2)
            .all(|i| t[i]["clips"].as_array().is_some_and(Vec::is_empty))
            .then_some(())
    });

    app.key("ctrl+shift+z");
    app.until("restore both recorded parts", 5., |a| {
        (tracks(a) == recorded).then_some(())
    });
    preserve_mixed_recording(&app, &recorded);
}

fn preserve_mixed_recording(app: &App, recorded: &Value) {
    for id in 0..2 {
        cmd(app, json!({"cmd":"arm_track","track":id,"armed":false}));
        let clip = &recorded[id]["clips"][0];
        cmd(
            app,
            json!({"cmd":"place_clip","clip":clip["id"],"start":0,"len":clip["len"]}),
        );
    }
    let voice = &recorded[1]["clips"][0];
    cmd(
        app,
        json!({"cmd":"edit_audio_clip","clip":voice["id"],"gain":0.75}),
    );
    cmd(
        app,
        json!({"cmd":"set_audio_warp","clip":voice["id"],"warp":{
            "enabled":true,"mode":"repitch","bpm":96
        }}),
    );
    cmd(app, json!({"cmd":"set_instrument","track":0,"plugin":SINE}));
    let octave = |a: &App| {
        let (status, params) = a.get("/api/engine/params?track=0");
        (status == 200).then_some(())?;
        params
            .as_array()?
            .iter()
            .find(|p| p["name"] == "octave")
            .cloned()
    };
    let param = app.until("synth octave", 15., octave);
    let raised = param["value"].as_f64().unwrap()
        + (param["max"].as_f64().unwrap() - param["min"].as_f64().unwrap()) / 4.;
    cmd(
        app,
        json!({"cmd":"set_param","track":0,"plugin":SINE,"id":param["id"],"value":raised}),
    );
    let tuned = |a: &App| ((octave(a)?["value"].as_f64()? - raised).abs() < 0.0001).then_some(());
    app.until("synth tuned up one octave", 5., tuned);
    for id in 0..2 {
        let (status, body) = app.post("/api/tracks/freeze", json!({"track":id}));
        assert_eq!(status, 200, "{body}");
    }
    let frozen = get(app, "/api/project")["project"]["tracks"].clone();
    for id in 0..2 {
        assert!(frozen[id]["frozen"]["timeline"].is_object());
    }
    let export = |name| {
        let (status, body) = app.post(
            "/api/bounce",
            json!({"name":name,"tail":0,"stems":[{"track":0},{"track":1}]}),
        );
        assert_eq!(status, 202, "{body}");
        let files = app.until("mixed audio export", 30., |a| {
            let b = get(a, "/api/bounce");
            assert_ne!(b["state"], "failed", "{b}");
            (b["state"] == "done").then(|| b["files"].clone())
        });
        let paths = files.as_array().unwrap();
        assert_eq!(paths.len(), 3);
        paths
            .iter()
            .map(|p| {
                let path = std::path::Path::new(p.as_str().unwrap());
                let (left, _) = super::step12::left_channel(path);
                assert!(peak(&left) > 0.001, "Silent export {}", path.display());
                std::fs::read(path).unwrap()
            })
            .collect::<Vec<_>>()
    };
    let reference = export("Original");
    let (status, body) = app.post("/api/projects/duplicate", json!({"name":"Mixed copy"}));
    assert_eq!(status, 200, "{body}");
    app.restart();
    assert_eq!(get(app, "/api/projects")["current"]["name"], "Mixed copy");
    assert_eq!(get(app, "/api/project")["project"]["tracks"], frozen);
    assert!(
        reference == export("Copy"),
        "The reopened mix or its stems changed"
    );
    for id in 0..2 {
        cmd(app, json!({"cmd":"unfreeze_track","track":id}));
    }
    app.until("restored synth octave", 15., tuned);
    let reopened = get(app, "/api/project");
    let clip = &reopened["project"]["tracks"][1]["clips"][0];
    assert_eq!(clip["audio"]["media"], voice["audio"]["media"]);
    assert_eq!(clip["comp"], voice["comp"]);
    assert_eq!(clip["audio"]["gain"], 0.75);
    assert_eq!(clip["audio"]["warp"]["bpm"], 96.);
}
