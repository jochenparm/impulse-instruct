//! The next browser follows a sound from the registry to the output, the track and the library.
use crate::app::{App, Opts, SINE};
use crate::{sound, step02};

fn search(app: &App, words: &str) {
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
#[ignore = "opens the next shell and auditions a plugin on the private sink"]
fn ci_next_browser_sound_library() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    search(&app, "test sine");
    app.click(&app.by_id(&format!("browser.instruments.{SINE}")));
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
    app.click(&app.by_id("browser.save.form"));
    app.click(&app.by_id("browser.save.name"));
    app.type_text("Private sine");
    app.click(&app.by_id("browser.save.tags"));
    app.type_text("soft");
    app.click(&app.by_id("browser.save"));
    search(&app, "private soft");
    let kept = app.until("the new sound with its user tag", 10.0, |a| {
        a.tree().nodes.into_iter().find(|n| {
            n.name() == Some("Private sine")
                && n.id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("browser.sounds."))
        })
    });
    app.click(&kept);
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
    app.click(&app.by_id("browser.load"));
    app.until("the kept state restored the gain", 15.0, |a| {
        let (_, v, _) = step02::live_and_assumed(a, "gain")?;
        step02::same(v, 0.25).then_some(())
    });
    app.click(&app.by_id("browser.save.form"));
    app.click(&app.by_id("browser.preview"));
    app.by_id("browser.waveform");
    search(&app, "");
    app.shot("browser-sound");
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
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let tracks: Vec<_> = (1..=12)
        .map(|n| serde_json::json!({"cmd":"add_track","name":format!("Part {n}")}))
        .collect();
    crate::window::command(&app, serde_json::json!({"cmds":tracks}));
    search(&app, "MIDI files");
    app.click(&app.by_id("browser.files.midi"));
    let open = || app.click(&app.by_id("browser.file.open"));
    let path = |expected: Option<&str>| {
        app.until(
            &format!("one visible Timeline MIDI file panel, expected path {expected:?}"),
            10.0,
            |app| {
                let tree = app.tree();
                let tab = tree.by_id("view.timeline")?;
                if tab.toggled != Some(true) {
                    return None;
                }
                let top = tab.bounds?[3];
                let bottom = tree.by_id("panel.detail.resize")?.bounds?[1];
                // by_id rejects duplicate controls. Check the visible viewport too:
                // this arrangement puts the panel below twelve track lanes.
                for id in [
                    "midi-file",
                    "midi-file.path",
                    "midi-file.import",
                    "midi-file.export",
                ] {
                    let [_, y, _, end] = tree.by_id(id)?.bounds?;
                    if y < top || end > bottom {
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
    app.click(&app.by_id("view.scenes"));
    open();
    path(Some("phrase.mid"));
    app.shot("browser-midi-files");
}
