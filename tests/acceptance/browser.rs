//! The next browser follows a sound from the registry to the output, the track and the library.
use crate::app::{App, Opts, SINE};
use crate::{sound, step02};

fn search(app: &App, words: &str) {
    app.expand_rail("browser");
    app.click(&app.by_id("browser.search"));
    app.key("ctrl+a");
    if words.is_empty() {
        app.key("BackSpace");
    } else {
        app.type_text(words);
    }
    app.key("Escape");
}

#[test]
#[ignore = "auditions and loads a Library row on the private display and sound server"]
fn ci_library_rows() {
    use crate::producer::{project, submit};
    use serde_json::json;

    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd": "add_track", "name": "Bass"},
            {"cmd": "add_track", "name": "Lead"}
        ]),
    );
    app.click(&app.by_id("track.1.select"));
    app.until("Lead selected", 5.0, |a| {
        (a.tree().by_id("track.1.select")?.toggled == Some(true)).then_some(())
    });
    let before = project(&app);
    app.expand_rail("browser");
    let tabs = [
        "instruments",
        "effects",
        "sounds",
        "presets",
        "styles",
        "projects",
        "files",
    ];
    for tab in tabs {
        app.by_id(&format!("browser.group.{tab}"));
    }
    app.click(&app.by_id("browser.fold"));
    for tab in tabs {
        app.by_id(&format!("browser.folded.{tab}"));
    }
    app.shot("library-folded");
    app.click(&app.by_id("browser.folded.effects"));
    app.until("Library reopens on Effects", 5.0, |a| {
        (a.tree().by_id("browser.heading")?.name()? == "Effects").then_some(())
    });
    app.click(&app.by_id("browser.fold"));
    app.by_id("browser.folded.search");
    app.key("ctrl+f");
    app.until("focus the Library search", 5.0, |a| {
        let t = a.tree();
        (t.nodes.get(t.focused?)?.id.as_deref() == Some("browser.search")).then_some(())
    });
    app.type_text("test sine");
    app.key("Escape");
    let row = format!("browser.instruments.{SINE}");
    let preview = format!("{row}.preview");
    let play = app.until("Sine preview available", 10.0, |a| {
        let t = a.tree();
        let play = t.by_id(&preview)?;
        (!play.disabled && t.by_id("browser.heading")?.name()? == "Instruments")
            .then(|| play.clone())
    });
    let capture = app.start_recording();
    app.click(&play);
    app.until("Sine row is playing", 10.0, |a| {
        let t = a.tree();
        let progress: f32 = t
            .by_id("browser.preview.progress")?
            .value
            .as_deref()?
            .parse()
            .ok()?;
        (progress >= 0.25 && t.by_id(&preview)?.name()? == "Stop preview of KM Test Sine")
            .then_some(())
    });
    app.shot("library-preview");
    app.until("Sine preview complete", 15.0, |a| {
        (a.tree().by_id(&preview)?.name()? == "Preview KM Test Sine").then_some(())
    });
    assert!(
        sound::peak(&capture.finish()) > 0.001,
        "the instrument preview was silent"
    );
    assert_eq!(project(&app), before, "preview changed the project");
    app.double_click(&app.by_id(&row));
    app.until("Sine loaded only on Lead", 10.0, |a| {
        let p = project(a);
        (p["tracks"][1]["instrument"]["plugin"] == SINE && p["tracks"][0] == before["tracks"][0])
            .then_some(())
    });
    search(&app, "test octave");
    let effect = "browser.effects.clap:kapellmeister.test.octave";
    app.double_click(&app.by_id(effect));
    app.until("a single MIDI effect on Lead", 10.0, |a| {
        let p = project(a);
        let inserts = p["tracks"][1]["inserts"].as_array()?;
        (inserts.len() == 1
            && inserts[0]["plugin"] == "clap:kapellmeister.test.octave"
            && p["tracks"][0] == before["tracks"][0])
            .then_some(())
    });
    app.resize(800, 500);
    app.expand_rail("browser");
    search(&app, "");
    app.click(&app.by_id("browser.group.effects"));
    app.until("the MIDI effect shows where it is used", 5., |a| {
        (a.tree().by_id(&format!("{effect}.usage"))?.name()? == "MIDI · on Lead").then_some(())
    });
    app.shot("library-minimum");
    app.click(&app.by_id("browser.fold"));
    app.by_id("browser.folded.files");
    app.shot("library-folded-minimum");
}

#[test]
#[ignore = "holds Library choices across track changes on a private display"]
fn ci_next_library_targets() {
    use crate::producer::{project, submit};
    use serde_json::json;

    let app = App::start(Opts::default());
    app.fullscreen();
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"set_instrument","track":0,"plugin":SINE}
        ]),
    );
    search(&app, "test sine");
    app.click(&app.by_id(&format!("browser.instruments.{SINE}")));
    app.click(&app.by_id("browser.save.form"));
    let name_sound = |name| {
        app.click(&app.by_id("browser.save.name"));
        app.type_text(name);
        app.until("Keep sound enabled", 5., |a| {
            let t = a.tree();
            let save = t.by_id("browser.save")?;
            (!save.disabled).then(|| save.clone())
        })
    };
    let keep = name_sound("Old bass");
    app.drag_with(
        &keep,
        0.,
        0.,
        || {
            submit(
                &app,
                json!([
                    {"cmd":"set_instrument","track":0,"plugin":null},
                    {"cmd":"set_instrument","track":0,"plugin":SINE},
                    {"cmd":"rename_track","track":0,"name":"Lead"}
                ]),
            );
        },
        || {
            app.until("replacement drawn before releasing Keep sound", 5., |a| {
                (a.tree().by_id("browser.load")?.name()? == "Load on Lead").then_some(())
            });
        },
    );
    assert!(app.tree().by_id("browser.save.name").is_none());
    app.click(&app.by_id("browser.save.form"));
    assert!(app.by_id("browser.save").disabled);
    // Keep sound must include edits even when no audio block drives the instrument.
    submit(
        &app,
        json!([{"cmd":"bypass_instrument","track":0,"plugin":SINE,"bypass":true}]),
    );
    app.until("the replacement instrument exposes its gain", 10., |a| {
        let (id, _, _) = step02::live_and_assumed(a, "gain")?;
        (id == 1).then_some(())
    });
    submit(
        &app,
        json!([{"cmd":"set_param","track":0,"plugin":SINE,"id":1,"value":0.75}]),
    );
    app.click(&name_sound("New bass"));
    let sound = app.dir.join("data/sounds/new-bass.json");
    app.until("the bypassed sound is published", 5., |_| {
        sound.exists().then_some(())
    });
    let state = std::fs::read(sound.with_extension("state")).unwrap();
    assert_eq!(&state[..8], &0.75_f64.to_le_bytes());
    assert_eq!(project(&app)["tracks"][0]["instrument"]["bypass"], true);
    app.click(&app.by_id("browser.save.form"));
    submit(&app, json!([{"cmd":"set_owner","track":0,"owner":"Nina"}]));
    search(&app, "classic acid");
    app.click(&app.by_id("browser.styles.acid_classic"));
    let style = |player: &str| {
        app.until("style for the current player", 5., |a| {
            let t = a.tree();
            let button = t.by_id("browser.style.apply")?;
            (button.name()? == format!("Set style for {player}")).then(|| button.clone())
        })
    };
    let apply = style("Nina");
    app.drag_with(
        &apply,
        0.,
        0.,
        || {
            submit(&app, json!([{"cmd":"set_owner","track":0,"owner":"Lena"}]));
        },
        || {
            let (x, y) = apply.center().unwrap();
            let [l, t, r, b] = style("Lena").bounds.unwrap();
            assert!(l < x && x < r && t < y && y < b && b < 1080.);
        },
    );
    assert!(project(&app)["styles"]["Lena"].is_null());
    app.click(&style("Lena"));
    app.until("a fresh click sets the new player's style", 5., |a| {
        (project(a)["styles"]["Lena"] == "acid_classic").then_some(())
    });
    assert!(project(&app)["styles"]["Nina"].is_null());
    assert!(!app.dir.join("data/sounds/old-bass.json").exists());
}

#[test]
#[ignore = "opens the window and auditions a plugin on the private sink"]
fn ci_next_browser_sound_library() {
    let app = App::start(Opts::default());
    assert_eq!(app.fullscreen(), (1920, 1080));
    const DELAY: &str = "clap:kapellmeister.test.delay";
    let label = |id: &str, name: &str| {
        app.until(&format!("{id} shows {name}"), 8.0, |a| {
            (a.tree().by_id(id)?.name()? == name).then_some(())
        })
    };
    let sine = format!("browser.instruments.{SINE}");
    search(&app, "test sine");
    label(&format!("{sine}.usage"), "Kapellmeister");
    label(&format!("{sine}.format"), "CLAP");
    app.click(&app.by_id(&sine));
    label("browser.inspector.name", "KM Test Sine");
    app.click(&app.by_id("browser.track.add"));
    app.click(&app.by_id("browser.load"));
    app.until("KM Test Sine running on the destination track", 30.0, |a| {
        let engine = a.get("/api/engine").1;
        engine["strips"]
            .as_array()?
            .iter()
            .any(|s| s["plugin"] == SINE && s["state"] == "running")
            .then_some(())
    });

    crate::producer::submit(
        &app,
        serde_json::json!([
            {"cmd":"rename_track","track":0,"name":"Bass"},
            {"cmd":"set_track_color","track":0,"color":7},
            {"cmd":"add_insert","strip":{"kind":"track","track":0},"plugin":DELAY},
            {"cmd":"add_insert","strip":{"kind":"master"},"plugin":DELAY}
        ]),
    );
    label(&format!("{sine}.usage"), "on Bass");
    search(&app, "test delay");
    let delay = format!("browser.effects.{DELAY}");
    label(&format!("{delay}.usage"), "on Bass, Master");
    label(&format!("{delay}.format"), "CLAP");

    search(&app, "quiet");
    let preset = app.until("Quiet in the browser's indexed presets", 30.0, |a| {
        a.tree().nodes.into_iter().find(|n| {
            n.name() == Some("Quiet")
                && n.id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("browser.presets."))
        })
    });
    app.click(&preset);
    label("browser.inspector.name", "Quiet");
    let recorder = app.start_recording();
    app.click(&app.by_id("browser.preview"));
    app.by_id("browser.waveform");
    app.until("the audition to play out", 15.0, |a| {
        (a.tree().by_id("browser.preview")?.name()? == "Preview").then_some(())
    });
    assert!(
        sound::peak(&recorder.finish()) > 0.001,
        "the preview must reach the output with transport stopped"
    );
    app.click(&app.by_id("browser.load"));
    app.until("Quiet's gain on the live instrument", 15.0, |a| {
        let (_, v, _) = step02::live_and_assumed(a, "gain")?;
        step02::same(v, 0.25).then_some(())
    });
    let collapsed_top = app.by_id("browser.actions.viewport").bounds.unwrap()[1];
    app.click(&app.by_id("browser.save.form"));
    app.click(&app.by_id("browser.save.name"));
    app.type_text("Round sub");
    app.click(&app.by_id("browser.save.tags"));
    app.type_text("dark, warm, round, low end");
    app.click(&app.by_id("browser.save"));
    search(&app, "round warm");
    let kept = app.until("the new sound with its user tag", 10.0, |a| {
        a.tree().nodes.into_iter().find(|n| {
            n.name() == Some("Round sub")
                && n.id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("browser.sounds."))
        })
    });
    app.click(&kept);
    label("browser.inspector.name", "Round sub");
    let (param, _, _) = step02::live_and_assumed(&app, "gain").expect("live gain");
    let (status, reply) = app.post(
        "/api/cmd",
        serde_json::json!({
            "cmd":"set_param", "track":0, "plugin":SINE, "id":param, "value":0.8
        }),
    );
    assert_eq!(status, 200, "{reply}");
    app.until("the destination's gain changed", 10.0, |a| {
        let (_, v, _) = step02::live_and_assumed(a, "gain")?;
        step02::same(v, 0.8).then_some(())
    });
    app.by_id("browser.save.name");
    app.click(&app.by_id("browser.load"));
    app.until("the kept state restored the gain", 15.0, |a| {
        let (_, v, _) = step02::live_and_assumed(a, "gain")?;
        step02::same(v, 0.25).then_some(())
    });
    let preview = app.until("the replaced instrument's keep fields close", 5.0, |a| {
        let tree = a.tree();
        tree.by_id("browser.save.name").is_none().then_some(())?;
        assert_eq!(
            tree.by_id("browser.actions.viewport")?.bounds?[1],
            collapsed_top
        );
        tree.by_id("browser.preview").cloned()
    });
    app.click(&preview);
    app.by_id("browser.waveform");
    search(&app, "");
    app.click(&app.by_id("browser.group.effects"));
    label("browser.inspector.name", "Round sub");
    label("browser.inspector.format", "CLAP");
    label("browser.inspector.tag.0", "dark");
    label("browser.preview", "Preview");
    label("browser.load", "Load on Bass");
    app.shot("browser-sound");
    assert!(app.tree().by_id("browser.audio").is_none());
    app.click(&app.by_id("browser.menu"));
    app.by_id("browser.rescan");
    app.click(&app.by_id("browser.audio"));
    app.until(
        "Audio setup opens the active output in Studio",
        10.0,
        |app| {
            let tree = app.tree();
            (tree.by_id("view.studio")?.toggled == Some(true)
                && tree.by_id("studio.audio.playing")?.name()?.contains("Hz"))
            .then_some(())
        },
    );
}

#[test]
#[ignore = "opens the shared MIDI file panel in the real Timeline"]
fn ci_next_browser_midi_files() {
    let app = App::start(Opts::default());
    let tracks: Vec<_> = (1..=12)
        .map(|n| serde_json::json!({"cmd":"add_track","name":format!("Part {n}")}))
        .collect();
    crate::window::command(&app, serde_json::json!({"cmds":tracks}));
    search(&app, "MIDI files");
    let open = || app.click(&app.by_id("browser.files.midi"));
    let path = |expected: Option<&str>| {
        app.until(
            &format!("one visible Browser MIDI file panel, expected path {expected:?}"),
            10.0,
            |app| {
                let tree = app.tree();
                let [rail_right, rail_top, _, rail_bottom] =
                    tree.by_id("panel.browser.resize")?.bounds?;
                let [left, top, right, bottom] = tree.by_id("browser.actions.viewport")?.bounds?;
                // The inspector scrolls inside the rail. A control can be within
                // the rail's bounds while only its bottom edge is visible.
                for id in [
                    "midi-file",
                    "midi-file.path",
                    "midi-file.import",
                    "midi-file.export",
                ] {
                    let [x, y, end, lower] = tree.by_id(id)?.bounds?;
                    if x < left.max(0.0)
                        || y < top.max(rail_top)
                        || end > right.min(rail_right)
                        || lower > bottom.min(rail_bottom)
                    {
                        return None;
                    }
                }
                let input = tree.by_id("midi-file.path")?;
                expected
                    .is_none_or(|text| input.value.as_deref() == Some(text))
                    .then(|| input.clone())
            },
        )
    };

    let focus_path = |expected| {
        app.click(&path(expected));
        app.until("click focuses the revealed path", 5.0, |app| {
            let tree = app.tree();
            (tree.nodes.get(tree.focused?)?.id.as_deref() == Some("midi-file.path")).then_some(())
        });
    };
    open();
    focus_path(None);
    app.type_text("phrase.mi");
    path(Some("phrase.mi"));
    open();
    focus_path(Some("phrase.mi"));
    app.key("End");
    app.type_text("d");
    path(Some("phrase.mid"));
    app.click(&app.by_id("view.timeline"));
    open();
    path(Some("phrase.mid"));
    app.shot("browser-midi-files");
}

#[test]
#[ignore = "audition, place and recover recordings on the private display and audio server"]
fn ci_next_audio_files() {
    use crate::producer::{project, submit};
    use serde_json::json;
    use std::fs;
    let app = App::start(Opts {
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    let folder = app.dir.join("home/Piano");
    fs::create_dir(&folder).unwrap();
    let write = |name: &str, hz: f64| {
        use kapellmeister::audio::capture::{Recording, wav};
        let samples = (0..144_000)
            .map(|i| (f64::from(i) * std::f64::consts::TAU * hz / 96_000.).sin() as f32 * 0.25)
            .collect();
        let bytes = wav(&Recording {
            sample_rate: 96_000,
            samples,
        });
        fs::write(folder.join(name), bytes).unwrap();
    };
    let recording = format!("Keys {}take.wav", "long ".repeat(38));
    write(&recording, 440.);
    write("Bass.wav", 220.);
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.timeline");
    app.expand_rail("browser");
    click("browser.group.files");
    click("audio.folder.Piano");
    let file = format!("audio.file.{recording}");
    app.by_id(&file);
    let initial = project(&app);
    let capture = app.start_recording();
    let preview = format!("audio.preview.{recording}");
    click(&preview);
    app.until("file preview is playing", 5., |a| {
        (a.tree().by_id(&preview)?.toggled == Some(true)).then_some(())
    });
    app.by_id("browser.preview.progress");
    app.shot("audio-files");
    app.until("file preview ends", 10., |a| {
        (a.tree().by_id(&preview)?.toggled == Some(false)).then_some(())
    });
    assert!(sound::peak(&capture.finish()) > 0.01);
    assert_eq!(project(&app), initial);
    let place = |id: &str| {
        let node = app.by_id(&file);
        let (x, y) = node.center().unwrap();
        let (tx, ty) = app.by_id(id).center().unwrap();
        app.drag(&node, tx - x, ty - y);
    };
    place("timeline.append");
    let copied = app.until("new audio track and placement", 10., |a| {
        let p = project(a);
        (p["tracks"][0]["clips"][0]["audio"]["media"]["sample_rate"] == 96000).then_some(p)
    });
    let t = &copied["tracks"][0];
    let start = t["timeline"][0]["start"].as_u64().unwrap();
    assert_eq!(start % 3840, 0);
    assert_eq!(t["timeline"][0]["len"], 2880);
    app.by_id(&format!("timeline.placement.0.{start}"));
    app.shot("audio-placed");
    app.key("ctrl+z");
    app.until("one Undo removes the imported track", 5., |a| {
        (project(a) == initial).then_some(())
    });
    app.key("ctrl+shift+z");
    app.until("Redo restores the placement", 5., |a| {
        (project(a) == copied).then_some(())
    });
    let add = |name| {
        submit(&app, json!([{"cmd":"add_audio_track","name":name}]))[0]["track"]
            .as_u64()
            .unwrap()
    };
    let track = add("Guitar");
    let lane = format!("timeline.track.{track}.lane");
    let from = app.by_id(&file);
    let (x, y) = from.center().unwrap();
    let (tx, ty) = app.by_id(&lane).center().unwrap();
    app.drag_then(&from, tx - x, ty - y, || {
        assert_eq!(app.post("/api/undo", json!({})).0, 200);
        assert_eq!(add("Brass"), track);
        app.until("render replacement before release", 5., |a| {
            (a.tree().by_id(&format!("track.{track}.select"))?.name()? == "Brass").then_some(())
        });
    });
    app.until("refuse an audio drop onto a replacement track", 5., |a| {
        (a.tree()
            .by_id("audio.message")?
            .name()?
            .contains("empty audio slot"))
        .then_some(())
    });
    assert!(
        project(&app)["tracks"][1]["clips"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    place(&lane);
    app.until("file lands on the existing track", 10., |a| {
        (project(a)["tracks"][1]["clips"][0]["audio"] == t["clips"][0]["audio"]).then_some(())
    });
    let scene = submit(&app, json!([{"cmd":"add_scene","name":"Verse"}]))[0]["scene"]
        .as_u64()
        .unwrap();
    click("view.scenes");
    let cell = format!("scenes.cell.{scene}.0");
    place(&format!("{cell}.select"));
    app.by_id(&format!("{cell}.miniature"));
    let saved = project(&app);
    assert_eq!(saved["tracks"][0]["clips"][1]["audio"]["looped"], true);
    app.shot("audio-slot");
    app.resize(800, 500);
    app.shot("audio-minimum");
    let [_, top, _, bottom] = app.by_id(&file).bounds.unwrap();
    assert!(
        top < bottom && bottom <= 500.,
        "file row at {top}..{bottom}"
    );
    app.fullscreen();
    let (status, reply) = app.post("/api/projects/checkpoint", json!({"name":"Samples"}));
    assert_eq!(status, 200, "{reply}");
    let digest = t["clips"][0]["audio"]["media"]["sha256"].as_str().unwrap();
    let original = fs::read_dir(app.dir.join("data/projects"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("media").join(format!("{digest}.wav")))
        .find(|f| f.is_file())
        .unwrap();
    fs::remove_file(&original).unwrap();
    app.restart();
    click("view.scenes");
    click(&format!("{cell}.select"));
    click("audio.locate");
    click("audio.folder.Piano");
    app.resize(800, 500);
    assert!(app.by_id(&file).bounds.unwrap()[3] <= 500.);
    click("audio.file.Bass.wav");
    app.by_id("audio.replace.confirm");
    app.shot("audio-confirm");
    click("audio.replace.cancel");
    assert_eq!(project(&app), saved);
    assert!(!original.exists());
    click(&file);
    app.until("restore the original without a new edit", 10., |a| {
        (original.is_file() && a.tree().by_id("audio.locate").is_none()).then_some(())
    });
    assert_eq!(project(&app), saved);
}
