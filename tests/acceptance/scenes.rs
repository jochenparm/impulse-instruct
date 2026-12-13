use crate::{
    app::{App, Opts},
    tree::Node,
    window::command,
};
use serde_json::{Value, json};
use std::time::Instant;

fn create(app: &App, commands: Vec<Value>, kind: &str) -> Vec<u64> {
    let reply = command(app, json!({"cmds":commands}));
    reply["created"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id[kind].as_u64().unwrap())
        .collect()
}
fn notes(i: usize) -> Value {
    let base = [36, 42, 48, 60, 67, 72][i % 6];
    json!([{"start":0,"len":480,"pitch":base},{"start":960,"len":240,"pitch":base+3},
           {"start":1680,"len":480,"pitch":base+7},{"start":2880,"len":720,"pitch":base+5}])
}
fn clip(track: u64, name: &str, index: usize) -> Value {
    json!({"cmd":"add_clip","track":track,"name":name,"bars":1,"notes":notes(index)})
}
fn assign(scene: u64, track: u64, clip: u64) -> Value {
    json!({"cmd":"set_scene_clip","scene":scene,"track":track,"clip":clip})
}
fn id(scene: u64, track: u64, control: &str) -> String {
    format!("scenes.cell.{scene}.{track}.{control}")
}
fn playing(app: &App, track: u64, clip: u64) -> bool {
    let p = app.get("/api/project").1;
    p["performance"]["playing"] == true
        && p["performance"]["active"][track.to_string()]["clip"] == clip
}
fn track_mix(project: &Value, id: u64) -> Option<&Value> {
    project["project"]["tracks"]
        .as_array()?
        .iter()
        .find(|track| track["id"] == id)?
        .get("mix")
}
fn bounds(node: &Node) -> [f64; 4] {
    node.bounds.unwrap()
}

#[test]
#[ignore = "drives the scene grid and mixer on a virtual display: scripts/acceptance.sh"]
fn ci_next_group_tracks() {
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Opts::default()
    });
    let tracks = create(
        &app,
        ["Kick", "Hats", "Bass", "Keys"]
            .into_iter()
            .map(|name| json!({"cmd":"add_track","name":name}))
            .collect(),
        "track",
    );
    let [kick, hats, bass, keys] = tracks[..] else {
        panic!()
    };
    let scene = create(
        &app,
        vec![json!({"cmd":"add_scene","name":"Opening"})],
        "scene",
    )[0];
    let clips = create(
        &app,
        tracks
            .iter()
            .enumerate()
            .map(|(i, &t)| clip(t, "Part", i))
            .collect(),
        "clip",
    );
    let mut setup = vec![];
    for (i, &track) in tracks.iter().enumerate() {
        setup.push(assign(scene, track, clips[i]));
        setup.push(json!({"cmd":"place_clip","clip":clips[i],"start":960*i,"len":3840}));
        setup.push(json!({"cmd":"set_track_color","track":track,"color":i}));
    }
    command(&app, json!({"cmds":setup}));
    let select = |t| app.by_id(&format!("track.{t}.select"));
    let group = |a, b| {
        app.click(&select(a));
        app.click_with(&select(b), "ctrl");
        app.key("ctrl+g");
        app.until("both selected tracks share a group", 5., |app| {
            let p = app.get("/api/project").1;
            let ts = p["project"]["tracks"].as_array()?;
            let parent = |t: u64| ts.iter().find(|row| row["id"] == t)?["parent"].as_u64();
            let id = parent(a)?;
            (parent(b) == Some(id) && app.tree().by_id(&format!("track.{id}.fold")).is_some())
                .then_some(id)
        })
    };
    let drums = group(kick, hats);
    command(
        &app,
        json!({"cmds":[
            {"cmd":"rename_track","track":drums,"name":"Drums"},
            {"cmd":"add_insert","strip":{"kind":"track","track":drums},"plugin":"clap:kapellmeister.test.delay"}
        ]}),
    );
    let rhythm = group(drums, bass);
    command(
        &app,
        json!({"cmd":"rename_track","track":rhythm,"name":"Rhythm"}),
    );
    app.click(&app.by_id(&format!("scenes.group.{scene}.{drums}")));
    app.until("the group launches its members alone", 5., |app| {
        (playing(app, kick, clips[0])
            && playing(app, hats, clips[1])
            && !playing(app, bass, clips[2]))
        .then_some(())
    });
    let toggle = |id: &str, hidden, mixer| {
        app.click(&app.by_id(id));
        app.until("folded track visibility", 5., |app| {
            let tree = app.tree();
            let base = if mixer { "mixer." } else { "" };
            (tree.by_id(&format!("{base}track.{kick}.select")).is_none() == hidden
                && tree.by_id(&format!("{base}track.{keys}.select")).is_some())
            .then_some(())
        });
    };
    toggle(&format!("track.{drums}.fold"), true, false);
    app.mixer();
    app.until("mixer follows the folded group", 5., |app| {
        let tree = app.tree();
        (tree.by_id(&format!("mixer.track.{kick}.select")).is_none()
            && tree.by_id(&format!("mixer.track.{drums}.arm")).is_none()
            && tree.by_id(&format!("mixer.track.{bass}.arm")).is_some())
        .then_some(())
    });
    app.shot("groups-scenes");
    let output = format!("mixer.track.{keys}.output");
    app.click(&app.by_id(&output));
    app.click(&app.by_id(&format!("{output}.{drums}")));
    app.until("routing to a folded group hides the track", 5., |app| {
        let project = app.get("/api/project").1;
        let rows = project["project"]["tracks"].as_array()?;
        (rows.iter().find(|t| t["id"] == keys)?["parent"] == drums
            && app.tree().by_id(&output).is_none())
        .then_some(())
    });
    app.key("ctrl+z");
    app.by_id(&output);
    let devices = format!("mixer.track.{drums}.devices");
    app.by_id(&devices);
    app.click(&app.by_id("menu.view"));
    app.click(&app.by_id("menu.view.mixer_devices"));
    app.until("View can hide the device row", 5., |app| {
        let tree = app.tree();
        (tree.by_id(&devices).is_none() && tree.by_id(&output).is_some()).then_some(())
    });
    app.key("Tab");
    app.by_id(&format!("timeline.track.{drums}.fold"));
    toggle(&format!("mixer.track.{drums}.fold"), false, true);
    app.by_id(&format!("mixer.track.{kick}.select"));
    app.shot("groups-timeline");
    toggle(&format!("timeline.track.{rhythm}.fold"), true, true);
    app.resize(800, 500);
    app.by_id(&format!("timeline.track.{rhythm}.fold"));
    app.shot("groups-minimum");
    app.key("ctrl+alt+m");
    app.until("group summary with the mixer closed", 5., |app| {
        let tree = app.tree();
        (tree.by_id("panel.mixer.resize").is_none()
            && tree
                .by_id(&format!("timeline.track.{rhythm}.fold"))
                .is_some())
        .then_some(())
    });
    app.shot("groups-lanes-minimum");
    app.key("ctrl+z");
    app.until("Undo outer rename", 5., |app| {
        let p = app.get("/api/project").1;
        (p["project"]["tracks"][0]["name"] == "Group").then_some(())
    });
    app.key("ctrl+z");
    app.until("one Undo removes only the outer group", 5., |app| {
        let project = app.get("/api/project").1;
        let tracks = project["project"]["tracks"].as_array()?;
        (tracks.len() == 5 && tracks[0]["id"] == drums && tracks[1]["parent"] == drums)
            .then_some(())
    });
}

#[test]
#[ignore = "drives the scene grid and mixer on a virtual display: scripts/acceptance.sh"]
fn ci_next_scenes() {
    let app = App::start(Opts::default());
    let names = ["Kick", "Hats", "Bass", "Chords", "Lead", "Voice"];
    let mut tracks = create(
        &app,
        vec![json!({"cmd":"add_track","name":names[0]})],
        "track",
    );
    let first = format!("track.{}.select", tracks[0]);
    let [left, _, right, _] = bounds(&app.by_id(&first));
    let tree = app.tree();
    assert!(tree.by_id("scenes.track.add").is_none());
    assert!(tree.by_id("track.add").is_none());
    assert!(tree.by_id("song.chain").is_none());
    app.click(&app.by_id("menu.create"));
    app.click(&app.by_id("menu.create.track"));
    let hats = app.until("Create adds a second track", 5.0, |app| {
        let project = app.get("/api/project").1;
        project["project"]["tracks"].as_array()?.get(1)?["id"].as_u64()
    });
    let next = bounds(&app.by_id(&format!("track.{hats}.select")));
    let pitch = next[0] - left;
    assert!((164.0..=188.0).contains(&pitch), "column pitch {pitch}");
    assert!(right <= next[0], "the new track overlaps the original");
    assert!(((right - left) - (next[2] - next[0])).abs() <= 2.0);
    command(
        &app,
        json!({"cmd":"rename_track","track":hats,"name":names[1]}),
    );
    tracks.push(hats);
    tracks.extend(create(
        &app,
        names[2..]
            .iter()
            .map(|n| json!({"cmd":"add_track","name":n}))
            .collect(),
        "track",
    ));
    let second = bounds(&app.by_id(&format!("track.{hats}.select")));
    assert!(
        ((second[0] - left) - pitch).abs() <= 2.0,
        "column pitch changed with track count"
    );
    let scenes = create(
        &app,
        ["Opening", "Build", "Break", "Return", "Outro"]
            .iter()
            .map(|n| json!({"cmd":"add_scene","name":n}))
            .collect(),
        "scene",
    );
    let voices = ["Downbeat", "Shimmer", "Undertow", "Glass", "Rise", "Answer"];
    let clips = create(
        &app,
        (0..tracks.len() * scenes.len())
            .map(|i| {
                let t = i % tracks.len();
                clip(
                    tracks[t],
                    &format!("{} {}", voices[t], i / tracks.len() + 1),
                    i,
                )
            })
            .collect(),
        "clip",
    );
    let mut setup = vec![json!({"cmd":"set_tempo","bpm":32})];
    for (i, &track) in tracks.iter().enumerate() {
        setup.push(json!({"cmd":"set_track_color","track":track,"color":([0,2,7,6,8,10][i])}));
        setup.push(json!({"cmd":"set_owner","track":track,"owner":(["Pulse","Clock","Low end","Harmony","Melody","Vox"][i])}));
        for (r, &scene) in scenes.iter().enumerate() {
            if (r + i) % 5 != 4 {
                setup.push(assign(scene, track, clips[r * tracks.len() + i]));
            }
        }
    }
    command(&app, json!({"cmds":setup}));
    let track = tracks[0];
    let select = id(scenes[0], track, "select");
    let launch = id(scenes[0], track, "launch");
    let detail = app.by_id("layout.panel.detail");
    if detail.toggled == Some(true) {
        app.click(&detail);
    }
    let body = app.until(
        "the closed detail panel and populated clip body are drawn",
        5.0,
        |app| {
            let t = app.tree();
            if t.by_id("layout.panel.detail")?.toggled != Some(false) || t.by_id(&launch).is_none()
            {
                return None;
            }
            t.by_id(&select).cloned()
        },
    );
    app.click(&body);
    app.until("selection opens Detail", 5.0, |app| {
        let t = app.tree();
        (t.by_id("layout.panel.detail")?.toggled == Some(true)
            && t.by_id(&select)?.toggled == Some(true))
        .then_some(())
    });
    assert_eq!(app.get("/api/project").1["performance"]["playing"], false);
    assert!(bounds(&app.by_id(&launch))[2] <= bounds(&app.by_id(&select))[0]);
    app.click(&app.by_id(&launch));
    app.until("clip launch starts playback", 5.0, |app| {
        playing(app, track, clips[0]).then_some(())
    });
    let next = id(scenes[1], track, "select");
    app.click(&app.by_id(&id(scenes[1], track, "launch")));
    app.until("the second clip names its landing bar", 5.0, |app| {
        app.tree()
            .by_id(&next)?
            .value
            .as_deref()?
            .starts_with("Queued · bar ")
            .then_some(())
    });
    app.shot("scenes-queued");
    app.until(
        "the queued clip lands and acquires its playhead",
        12.0,
        |app| {
            app.tree()
                .by_id(&next)?
                .value
                .as_deref()?
                .starts_with("Playing · ")
                .then_some(())
        },
    );
    assert!(playing(&app, track, clips[tracks.len()]));
    app.mixer();
    // Each control submits against the track displayed in its frame.
    for field in ["mute", "solo", "arm"] {
        let id = format!("mixer.track.{track}.{field}");
        app.click(&app.by_id(&id));
        app.until(
            &format!("{field} is applied to track {track}"),
            5.0,
            |app| {
                let p = app.get("/api/project").1;
                let applied = if field == "arm" {
                    p["performance"]["arming"]["tracks"] == serde_json::json!([track])
                } else {
                    track_mix(&p, track)?[field] == true
                };
                (applied && app.tree().by_id(&id)?.toggled == Some(true)).then_some(())
            },
        );
    }
    for meter in [
        "mixer.master.level".to_string(),
        format!("mixer.track.{track}.level"),
    ] {
        let meter = app.by_id(&meter);
        assert_eq!(meter.role, "Meter");
        let value = meter.value.unwrap();
        assert!(
            value.contains("L ") && value.contains("R ") && value.contains("held"),
            "{value}"
        );
    }
    let g = app.by_id(&format!("mixer.track.{track}.gain"));
    app.drag(&g, 0.0, 24.0);
    app.until("the track gain is lowered", 5.0, |app| {
        let p = app.get("/api/project").1;
        (track_mix(&p, track)?["gain"].as_f64()? < 1.0).then_some(())
    });
    app.shot("scenes-playing");
    let divider = app.by_id("panel.mixer.resize");
    let before = bounds(&divider)[1];
    app.drag(&divider, 0.0, -90.0);
    app.until(
        "the enlarged mixer shows its whole track selector",
        5.0,
        |app| {
            let t = app.tree();
            let viewport = bounds(t.find("Kick mixer viewport")?);
            let selector = bounds(t.by_id(&format!("mixer.track.{track}.select"))?);
            let grip = bounds(t.by_id("panel.mixer.resize")?);
            (grip[1] < before
                && selector[1] >= viewport[1]
                && selector[3] <= viewport[3]
                && t.by_id("panel.detail.resize").is_none())
            .then_some(())
        },
    );
    app.shot("scenes-expanded-mixer");
    app.drag(&app.by_id("panel.mixer.resize"), 0.0, 90.0);
    command(&app, json!({"cmd":"stop"}));
    let empty = id(scenes[0], tracks[4], "select");
    app.click(&app.by_id(&empty));
    let add = format!("scene.{}.track.{}.clip.add", scenes[0], tracks[4]);
    app.click(&app.by_id(&add));
    let created = app.until("the new clip is assigned and selected", 5.0, |app| {
        let p = app.get("/api/project").1;
        app.tree().by_id(&empty)?.toggled.filter(|b| *b)?;
        p["project"]["scenes"][0]["clips"][tracks[4].to_string()].as_u64()
    });
    app.right_click(&app.by_id(&empty));
    app.click(&app.by_id(&format!("clip.{created}.lock")));
    app.until("the cell exposes its lock", 5.0, |app| {
        (app.tree().by_id(&empty)?.value.as_deref() == Some("Locked")).then_some(())
    });
    app.right_click(&app.by_id(&empty));
    app.click(&app.by_id(&format!("clip.{created}.remove")));
    app.until("removing the clip clears its slot", 5.0, |app| {
        (app.tree().by_id(&empty)?.value.as_deref() == Some("Empty")).then_some(())
    });
    stress(&app, &tracks, &scenes);
}

/// A filled 32-track by 64-scene set, with a different note miniature per cell.
/// Only intersecting cells enter the real window's widget and paint lists.
fn stress(app: &App, initial_tracks: &[u64], initial_scenes: &[u64]) {
    let mut tracks = initial_tracks.to_vec();
    tracks.extend(create(
        app,
        (tracks.len()..32)
            .map(|i| json!({"cmd":"add_track","name":format!("Track {i}")}))
            .collect(),
        "track",
    ));
    let mut scenes = initial_scenes.to_vec();
    scenes.extend(create(
        app,
        (scenes.len()..64)
            .map(|i| json!({"cmd":"add_scene","name":format!("Scene {i}")}))
            .collect(),
        "scene",
    ));
    // Batch related clips and their assignments into small transactions.
    for (chunk, rows) in scenes.chunks(8).enumerate() {
        let mut commands = Vec::new();
        for (row, _) in rows.iter().enumerate() {
            for (col, &track) in tracks.iter().enumerate() {
                commands.push(clip(
                    track,
                    &format!("Part {}.{}", chunk * 8 + row + 1, col + 1),
                    col + row,
                ));
            }
        }
        let clips = create(app, commands, "clip");
        let assigned: Vec<_> = rows
            .iter()
            .flat_map(|&scene| tracks.iter().map(move |&track| (scene, track)))
            .zip(clips)
            .map(|((scene, track), clip)| assign(scene, track, clip))
            .collect();
        command(app, json!({"cmds":assigned}));
    }
    app.mixer();
    let tree = app.until("the full stress project reaches the window", 5.0, |app| {
        let tree = app.tree();
        let launch = tree.by_id(&id(scenes[0], tracks[0], "launch"))?;
        if launch.name() != Some("Launch Part 1.1") {
            return None;
        }
        tree.by_id(&format!("mixer.track.{}.select", tracks[6]))?;
        Some(tree)
    });
    // Owned and unowned strips have the same baseline under their columns.
    for control in ["gain", "select"] {
        let owned = bounds(
            tree.by_id(&format!("mixer.track.{}.{control}", tracks[0]))
                .unwrap(),
        );
        let unowned = bounds(
            tree.by_id(&format!("mixer.track.{}.{control}", tracks[6]))
                .unwrap(),
        );
        assert_eq!(
            [owned[1], owned[3]],
            [unowned[1], unowned[3]],
            "aligned {control}"
        );
    }
    let visible = tree
        .all(|n| {
            n.id.as_deref()
                .is_some_and(|id| id.starts_with("scenes.cell.") && id.ends_with(".select"))
        })
        .len();
    assert!((1..32 * 64).contains(&visible), "{visible} drawn cells");
    let track = tracks[0];
    let header = format!("track.{track}.select");
    let fader = format!("mixer.track.{track}.gain");
    let fixed = [header.as_str(), &fader, "mixer.master.gain"].map(|id| bounds(&app.by_id(id)));
    let first = id(scenes[0], track, "select");
    let y = bounds(&app.by_id(&first))[1];
    app.scroll_down(&app.by_id(&first));
    app.until("one notch scrolls the rows", 5.0, |app| {
        let t = app.tree();
        let moved = t.by_id(&first).is_none_or(|n| bounds(n)[1] < y - 1.0);
        moved.then_some(())
    });
    assert_eq!(
        [header.as_str(), &fader, "mixer.master.gain"].map(|id| bounds(&app.by_id(id))),
        fixed
    );
    command(app, json!({"cmd":"play"}));
    let middle = id(scenes[2], track, "select");
    let master = bounds(&app.by_id("mixer.master.gain"));
    let old_left = bounds(&app.by_id(&id(scenes[2], tracks[1], "launch")))[0];
    let strip = format!("mixer.track.{}.select", tracks[1]);
    let strip_left = bounds(&app.by_id(&strip))[0];
    {
        let _shift = app.hold("shift");
        app.scroll_down(&app.by_id(&middle));
    }
    app.until(
        "scrolling the clip grid leaves the mixer in place",
        5.0,
        |app| {
            let tree = app.tree();
            let launch = bounds(tree.by_id(&id(scenes[2], tracks[1], "launch"))?)[0];
            let x = bounds(tree.by_id(&strip)?)[0];
            (launch < old_left - 1.0 && x == strip_left).then_some(())
        },
    );
    assert_eq!(bounds(&app.by_id("mixer.master.gain")), master);
    let frame = app.tree().frame;
    let start = Instant::now();
    let elapsed_frames = app.until(
        "the populated scene grid keeps painting during playback",
        10.0,
        |app| {
            let n = app.tree().frame.saturating_sub(frame);
            (n >= 30).then_some(n)
        },
    );
    eprintln!(
        "32×64: {visible} visible cells, {elapsed_frames} frames in {:.3}s",
        start.elapsed().as_secs_f64()
    );
    app.shot("scenes-32x64");
}

#[test]
#[ignore = "drives a song with shared clips on a virtual display: scripts/acceptance.sh"]
fn ci_next_scenes_shared_clip() {
    let app = App::start(Opts::default());
    let tracks = create(
        &app,
        vec![
            json!({"cmd":"add_track","name":"Drums"}),
            json!({"cmd":"add_track","name":"Bass"}),
        ],
        "track",
    );
    let clips = create(
        &app,
        vec![clip(tracks[0], "Pulse", 0), clip(tracks[1], "Line", 2)],
        "clip",
    );
    let scenes = create(
        &app,
        vec![
            json!({"cmd":"add_scene","name":"Both"}),
            json!({"cmd":"add_scene","name":"Drums only"}),
        ],
        "scene",
    );
    command(
        &app,
        json!({"cmds":[assign(scenes[0],tracks[0],clips[0]),assign(scenes[0],tracks[1],clips[1]),assign(scenes[1],tracks[0],clips[0]),{"cmd":"set_song","slots":[{"scene":scenes[0],"bars":8},{"scene":scenes[1],"bars":8}],"looped":false},{"cmd":"play_song"}]}),
    );
    let first = format!("scene.{}.launch", scenes[0]);
    let second = format!("scene.{}.launch", scenes[1]);
    let tree = app.until("the first song slot is playing", 5.0, |app| {
        let tree = app.tree();
        (tree.by_id(&first)?.toggled == Some(true)).then_some(tree)
    });
    assert_eq!(
        tree.by_id(&second).unwrap().toggled,
        Some(false),
        "the next scene shares the drum clip with the playing slot"
    );
}

#[test]
#[ignore = "drives a fader drag across a view switch on a virtual display: scripts/acceptance.sh"]
fn ci_next_scenes_interrupted_fader() {
    let app = App::start(Opts::default());
    let tracks = create(
        &app,
        vec![json!({"cmd":"add_track","name":"Lead"})],
        "track",
    );
    let id = format!("mixer.track.{}.gain", tracks[0]);
    app.mixer();
    let fader = app.by_id(&id);
    let initial = fader.value.as_deref().expect("fader exposes its gain");
    app.drag_then(&fader, 0.0, 28.0, || {
        assert_ne!(
            app.by_id(&id).value.as_deref(),
            Some(initial),
            "held fader has a draft gain"
        );
        app.key("ctrl+alt+m");
        app.until("the mixer closes while the pointer is held", 5.0, |app| {
            app.tree()
                .by_id("panel.mixer.resize")
                .is_none()
                .then_some(())
        });
    });
    app.mixer();
    assert_eq!(
        app.get("/api/project").1["project"]["tracks"][0]["mix"]["gain"],
        1.0
    );
    assert_eq!(
        app.by_id(&id).value.as_deref(),
        Some(initial),
        "a release outside the mixer discards the drag"
    );
}

#[test]
#[ignore = "choose a send tap in the mixer and Studio on a private display"]
fn ci_next_send_taps() {
    let app = App::start(Opts {
        no_audio: true,
        private_midi: true,
        ..Default::default()
    });
    app.fullscreen();
    command(
        &app,
        json!({"cmds":[
            {"cmd":"add_track","name":"Voice"},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_bus","name":"Plate"},
            {"cmd":"add_bus","name":"Echo"},
            {"cmd":"set_send","track":1,"bus":2,"level":0.5}
        ]}),
    );
    app.mixer();
    let button = "mixer.track.0.send.2.tap";
    let click = |id: &str| app.click(&app.by_id(id));
    let sends = || app.get("/api/project").1["project"]["tracks"][0]["sends"].clone();
    let shown = |name: &str| {
        app.until(name, 5., |a| {
            (a.tree().by_id(button)?.name()? == name).then_some(())
        });
    };
    let one_row = || {
        let [left, top, right, bottom] = bounds(&app.by_id(button));
        assert!(bottom - top <= 24., "wrapped send label");
        let next = bounds(&app.by_id("mixer.track.0.send.3.tap"));
        assert!(left < right && right < next[0], "overlapping send buttons");
    };
    shown("Post");
    one_row();
    click(button);
    shown("Pre");
    assert_eq!(sends(), json!([{"bus":2,"level":0.0,"tap":"pre"}]));
    app.key("ctrl+z");
    shown("Post");
    assert_eq!(sends(), json!([]));
    app.key("ctrl+shift+z");
    shown("Pre");
    app.drag(&app.by_id("mixer.track.0.send.2.level"), 0., -32.);
    app.until("the knob preserves Pre", 5., |_| {
        let s = sends();
        (s[0]["level"].as_f64()? > 0. && s[0]["tap"] == "pre").then_some(())
    });
    app.until("Plate counts both sends", 5., |a| {
        (a.tree().by_id("mixer.bus.2.sources")?.name()? == "2 sends in · 1 Pre").then_some(())
    });
    app.shot("mixer-sends");
    let kept = sends();
    click("view.studio");
    click("studio.mixer");
    shown("Pre");
    click(button);
    shown("Post");
    assert_eq!(sends()[0]["level"], kept[0]["level"]);
    click("view.scenes");
    app.by_id("panel.mixer.resize");
    shown("Post");
    app.drag_with(
        &app.by_id(button),
        0.,
        0.,
        || {
            command(
                &app,
                json!({"cmds":[
                    {"cmd":"set_send","track":0,"bus":2,"level":null},
                    {"cmd":"set_send","track":0,"bus":2,"level":0.25}
                ]}),
            );
        },
        || {},
    );
    assert_eq!(sends(), json!([{"bus":2,"level":0.25}]));
    app.resize(800, 500);
    shown("Post");
    click(button);
    shown("Pre");
    one_row();
    app.shot("mixer-sends-minimum");
}

#[test]
#[ignore = "drives track sends and return faders on the private display: scripts/acceptance.sh"]
fn ci_next_mixer_returns() {
    let app = App::start(Opts::default());
    let tracks = create(
        &app,
        vec![
            json!({"cmd":"add_track","name":"Bass"}),
            json!({"cmd":"add_track","name":"Lead"}),
        ],
        "track",
    );
    let buses = create(
        &app,
        vec![
            json!({"cmd":"add_bus","name":"Plate"}),
            json!({"cmd":"add_bus","name":"Echo"}),
        ],
        "bus",
    );
    let (bass, lead) = (tracks[0], tracks[1]);
    let (plate, echo) = (buses[0], buses[1]);
    app.mixer();
    let ids = [
        format!("mixer.track.{bass}.gain"),
        format!("mixer.track.{lead}.gain"),
        format!("mixer.bus.{plate}.gain"),
        format!("mixer.bus.{echo}.gain"),
        "mixer.master.gain".into(),
    ];
    let faders = ids.map(|id| bounds(&app.by_id(&id)));
    for pair in faders.windows(2) {
        assert!(pair[0][2] < pair[1][0], "separate channel faders: {pair:?}");
        assert_eq!(
            (pair[0][1], pair[0][3]),
            (pair[1][1], pair[1][3]),
            "gain ranges line up"
        );
    }
    let send = format!("mixer.track.{bass}.send.{echo}.level");
    app.drag(&app.by_id(&send), 0.0, -32.0);
    app.until("the bass knob connects only its Echo send", 5.0, |app| {
        let p = app.get("/api/project").1;
        let s = &p["project"]["tracks"][0]["sends"];
        (s.as_array()?.len() == 1
            && s[0]["bus"] == echo
            && s[0]["level"].as_f64()? > 0.0
            && p["project"]["tracks"][1]["sends"].as_array()?.is_empty())
        .then_some(())
    });
    let gain = format!("mixer.bus.{echo}.gain");
    let pan = format!("mixer.bus.{echo}.pan");
    app.drag(&app.by_id(&gain), 0.0, 24.0);
    app.drag(&app.by_id(&pan), 25.0, 0.0);
    app.click(&app.by_id(&format!("mixer.bus.{echo}.mute")));
    app.until("only Echo changed gain, pan and mute", 5.0, |app| {
        let p = app.get("/api/project").1;
        let returns = &p["project"]["buses"];
        let dest = &returns[1]["mix"];
        (returns[0]["mix"]["gain"] == 1.0
            && returns[0]["mix"]["pan"] == 0.0
            && returns[0]["mix"]["mute"] == false
            && dest["gain"].as_f64()? < 1.0
            && dest["pan"].as_f64()? > 0.0
            && dest["mute"] == true)
            .then_some(())
    });
    app.drag_then(&app.by_id(&send), 0.0, -27.0, || {
        command(
            &app,
            json!({"cmd":"set_send","track":bass,"bus":echo,"level":null}),
        );
        command(
            &app,
            json!({"cmd":"set_send","track":bass,"bus":echo,"level":0.4}),
        );
    });
    assert_eq!(
        app.get("/api/project").1["project"]["tracks"][0]["sends"][0]["level"],
        0.4,
        "releasing the old knob preserves the reconnected route"
    );
    let retired = create(
        &app,
        vec![json!({"cmd":"add_bus","name":"Temporary"})],
        "bus",
    )[0];
    let held = format!("mixer.bus.{retired}.gain");
    app.drag_with(
        &app.by_id(&held),
        0.0,
        28.0,
        || {
            assert_eq!(app.post("/api/undo", Value::Null).0, 200);
            app.until("the original return leaves the mixer", 5.0, |app| {
                app.tree().by_id(&held).is_none().then_some(())
            });
            assert_eq!(
                create(
                    &app,
                    vec![json!({"cmd":"add_bus","name":"Replacement"})],
                    "bus"
                ),
                [retired]
            );
            app.until(
                "the replacement return appears under its reused ID",
                5.0,
                |app| (app.tree().by_id(&held)?.name() == Some("Replacement gain")).then_some(()),
            );
        },
        || {},
    );
    let p = app.get("/api/project").1;
    let replacement = p["project"]["buses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == retired)
        .unwrap();
    assert_eq!(
        replacement["mix"]["gain"], 1.0,
        "a press on the removed return cannot move its replacement"
    );
    app.key("Tab");
    app.until(
        "the same mixer occupies the Timeline's bottom",
        5.0,
        |app| {
            let t = app.tree();
            (t.by_id("view.timeline")?.toggled == Some(true)
                && t.by_id("panel.mixer.resize").is_some()
                && t.by_id(&pan).is_some())
            .then_some(())
        },
    );
    app.shot("mixer-returns");
}

#[test]
#[ignore = "holds mixer buttons across an undo and a fresh channel allocation"]
fn ci_next_mixer_switches_keep_the_pressed_channel() {
    let app = App::start(Opts::default());
    app.mixer();
    for (kind, control, label) in [
        ("bus", "mute", "Mute"),
        ("track", "mute", "Mute"),
        ("track", "solo", "Solo"),
        ("track", "arm", "Arm"),
        ("track", "select", ""),
    ] {
        let add = format!("add_{kind}");
        let retired = create(&app, vec![json!({"cmd":add, "name":"Temporary"})], kind)[0];
        let key = format!("mixer.{kind}.{retired}.{control}");
        let replacement = format!("{label} Replacement");
        let revision = std::cell::Cell::new(0);
        app.drag_with(
            &app.by_id(&key),
            0.0,
            0.0,
            || {
                assert_eq!(app.post("/api/undo", Value::Null).0, 200);
                assert_eq!(
                    create(&app, vec![json!({"cmd":add, "name":"Replacement"})], kind),
                    [retired]
                );
                app.until("the held button displays its new owner", 5.0, |app| {
                    (app.tree().by_id(&key)?.name() == Some(replacement.trim())).then_some(())
                });
                revision.set(crate::producer::rev(&app));
            },
            || {},
        );
        assert_eq!(
            crate::producer::rev(&app),
            revision.get(),
            "{kind} {control} wrote to the new project state"
        );
        let witness = if control == "select" {
            format!("track.{retired}.select")
        } else {
            key.clone()
        };
        assert_eq!(
            app.by_id(&witness).toggled,
            Some(false),
            "{kind} {control} received the old press"
        );
        app.click(&app.by_id(&key));
        app.until("a fresh click operates the replacement", 5.0, |app| {
            (app.tree().by_id(&witness)?.toggled == Some(true)).then_some(())
        });
    }
}

#[test]
#[ignore = "holds the Scenes launch button across a reassignment on the private display"]
fn ci_scene_launch_keeps_the_clip_that_was_pressed() {
    let app = App::start(Opts::default());
    let track = create(
        &app,
        vec![json!({"cmd":"add_track","name":"Keys"})],
        "track",
    )[0];
    let scene = create(
        &app,
        vec![json!({"cmd":"add_scene","name":"Verse"})],
        "scene",
    )[0];
    let clips = create(
        &app,
        vec![clip(track, "Pulse", 0), clip(track, "Answer", 1)],
        "clip",
    );
    let (a, b) = (clips[0], clips[1]);
    let launch_id = id(scene, track, "launch");
    let launch = |name| {
        let label = format!("Launch {name}");
        app.until(&label, 5.0, |app| {
            let tree = app.tree();
            let node = tree.by_id(&launch_id)?;
            (!node.disabled && node.name() == Some(&label)).then(|| node.clone())
        })
    };
    let stopped = || {
        let state = app.get("/api/project").1;
        assert_eq!(
            state["performance"]["playing"], false,
            "unexpected playback after a held Launch"
        );
        assert!(
            state["performance"]["active"]
                .as_object()
                .unwrap()
                .is_empty(),
            "a clip was launched: {}",
            state["performance"]["active"]
        );
    };
    let reset = || {
        command(
            &app,
            json!({"cmds":[{"cmd":"stop"},{"cmd":"stop_clip","track":track},assign(scene,track,a)]}),
        );
        stopped();
        launch("Pulse")
    };

    let original = reset();
    app.drag_then(&original, 0.0, 0.0, stopped);
    app.until("releasing an unchanged Launch starts Pulse", 5.0, |app| {
        playing(app, track, a).then_some(())
    });

    for restore in [false, true] {
        let pressed = reset();
        let press_bounds = bounds(&pressed);
        app.drag_then(&pressed, 0.0, 0.0, || {
            command(&app, assign(scene, track, b));
            assert_eq!(bounds(&launch("Answer")), press_bounds);
            if restore {
                command(&app, assign(scene, track, a));
                assert_eq!(bounds(&launch("Pulse")), press_bounds);
            }
            stopped();
        });
        let (current, name) = if restore { (a, "Pulse") } else { (b, "Answer") };
        // The release frame has drawn. Wait for the conductor behind any launch it submitted.
        command(&app, assign(scene, track, current));
        stopped();

        app.click(&launch(name));
        app.until(
            "a fresh press launches the currently assigned clip",
            5.0,
            |app| playing(app, track, current).then_some(()),
        );
    }
}
