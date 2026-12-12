// ─── tests/sounds_tests.rs ────────────────────────────────────────────────────
// The sound library: what a sound is tagged with from listening, how sounds
// are kept and found, and the tools that save one and put one on a track.
// The audition uses the in-repository test instrument through a real helper.

use std::f32::consts::TAU;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use km_ipc::wire::{Format, PluginDesc};
use serde_json::{Value, json};

use crate::agent::listen::tags;
use crate::agent::sounds::{Sound, Sounds, Source, keep, put, rows};
use crate::agent::tools::{
    Effect, PluginInfo, Stage, World, player_tools, producer_tools, run_tool,
};
use crate::agent::{self, Memory, Model, Models, Outside, PRODUCER, prompt_turn};
use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::conductor::spawn;
use crate::engine::params::Parameters;
use crate::engine::registry::{Entry, Registry};
use crate::engine::supervisor::{ListenPoint, Listened, Preset};
use crate::llm::chat::ToolCall;
use crate::llm::mock::{MockBackend, calls, says};
use crate::model::{LockTarget, TrackId};

const SYNTH: &str = "clap:test.synth";
const RATE: u32 = 48_000;

fn heard(seconds: f32, frame: impl Fn(f32) -> [f32; 2]) -> Listened {
    let frames = (seconds * RATE as f32) as usize;
    Listened {
        sample_rate: RATE,
        frames: (0..frames).map(|i| frame(i as f32 / RATE as f32)).collect(),
    }
}

fn sine(hz: f32, level: f32, t: f32) -> f32 {
    level * (TAU * hz * t).sin()
}

/// A folder of its own for one test's files.
fn home(test: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "km-sounds-test-{}-{test}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn sound(name: &str, role: &str, tags: &[&str]) -> Sound {
    Sound {
        name: name.into(),
        plugin: SYNTH.into(),
        role: role.into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        author: String::new(),
    }
}

// ─── tags from listening ──────────────────────────────────────────────────────

#[test]
fn a_sound_is_tagged_by_register_brightness_shape_and_width() {
    // A held low sine, the same on both sides.
    let sub = heard(2.0, |t| [sine(45.0, 0.3, t); 2]);
    assert_eq!(tags(&sub), ["sub", "dark", "sustained", "mono"]);
    // A bass note with a few overtones.
    let bass = heard(2.0, |t| {
        [(1..=3)
            .map(|n| sine(110.0 * n as f32, 0.2 / n as f32, t))
            .sum(); 2]
    });
    assert_eq!(tags(&bass), ["low", "dark", "sustained", "mono"]);
    // A short bright blip twice a second, different on each side.
    let blip = |t: f32, hz: f32| {
        let since = t % 0.5;
        (-since * 60.0).exp() * (sine(hz, 0.4, t) + sine(hz * 9.0, 0.3, t))
    };
    let pluck = heard(2.0, |t| [blip(t, 660.0), blip(t, 990.0)]);
    assert_eq!(tags(&pluck), ["mid", "bright", "short", "wide"]);
    // High and on one side only: nothing is said about width.
    let whistle = heard(2.0, |t| [sine(2500.0, 0.2, t) + sine(5000.0, 0.2, t), 0.0]);
    assert_eq!(tags(&whistle), ["bright", "sustained"]);
    assert!(tags(&heard(2.0, |_| [0.0, 0.0])).is_empty());
}

// ─── on disk ──────────────────────────────────────────────────────────────────

#[test]
fn sounds_are_kept_by_name_and_never_written_over() {
    let dir = home("keep");
    let sounds = Sounds::at(&dir);
    assert!(sounds.list().is_empty());
    let first = sounds
        .save(&sound("Rubber Bass!", "bass", &["round"]), b"one")
        .unwrap();
    let second = sounds
        .save(&sound("rubber bass", "bass", &[]), b"two")
        .unwrap();
    let third = sounds.save(&sound("  ", "fx", &[]), b"three").unwrap();
    assert_eq!(
        (first.as_str(), second.as_str(), third.as_str()),
        ("rubber-bass", "rubber-bass-2", "sound")
    );
    assert_eq!(
        sounds.source("rubber-bass"),
        Ok(Source::State(b"one".to_vec()))
    );
    assert_eq!(
        sounds.source("rubber-bass-2"),
        Ok(Source::State(b"two".to_vec()))
    );
    let listed = sounds.list();
    let ids: Vec<&str> = listed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["rubber-bass", "rubber-bass-2", "sound"]);
    assert_eq!(listed[0].1, sound("Rubber Bass!", "bass", &["round"]));
    assert!(dir.join("sounds/rubber-bass.json").exists());

    // An id is never a path, and an unknown one is said to be unknown.
    for id in [
        "../rubber-bass",
        "/etc/passwd",
        "Rubber-Bass",
        "",
        "nothing",
    ] {
        let why = sounds.source(id).unwrap_err();
        assert!(why.starts_with("there is no sound"), "{id}: {why}");
    }
    // A description the user broke while editing it is left out, not deleted.
    std::fs::write(dir.join("sounds/sound.json"), "{").unwrap();
    assert_eq!(sounds.list().len(), 2);
    // One edited by hand with no tags still reads.
    let by_hand = r#"{"name":"Mine","plugin":"clap:test.synth","role":"lead"}"#;
    std::fs::write(dir.join("sounds/mine.json"), by_hand).unwrap();
    std::fs::write(dir.join("sounds/mine.state"), b"patch").unwrap();
    assert!(
        sounds
            .list()
            .iter()
            .any(|(id, s)| id == "mine" && s.tags.is_empty())
    );
}

#[test]
fn sounds_are_found_by_words_and_say_when_their_plugin_is_missing() {
    let library = [
        (
            "rubber-bass".to_string(),
            sound("Rubber Bass", "bass", &["round", "dub"]),
        ),
        (
            "glass-pad".to_string(),
            sound("Glass Pad", "pad", &["bright", "wide"]),
        ),
        (
            "tin-lead".to_string(),
            Sound {
                plugin: "vst3:gone".into(),
                ..sound("Tin Lead", "lead", &["thin"])
            },
        ),
    ];
    let installed = [PluginInfo {
        key: SYNTH.into(),
        name: "Test Synth".into(),
        vendor: "Kapellmeister".into(),
        instrument: true,
        midi_effect: false,
    }];
    assert_eq!(
        rows(&library, &installed, None),
        [
            "rubber-bass  \"Rubber Bass\" (Test Synth): bass; round, dub",
            "glass-pad  \"Glass Pad\" (Test Synth): pad; bright, wide",
            "tin-lead  \"Tin Lead\" (vst3:gone, not installed here): lead; thin",
        ]
    );
    let found = |query| rows(&library, &installed, Some(query)).len();
    assert_eq!(
        (
            found("BASS dub"),
            found("bright"),
            found("test synth"),
            found("bass pad")
        ),
        (1, 1, 2, 0)
    );
}

#[test]
fn the_presets_a_plugin_ships_with_are_sounds_too() {
    let dir = home("presets");
    let sounds = Sounds::at(&dir);
    assert!(!sounds.indexed(SYNTH));
    // A plugin without presets leaves nothing behind, and is asked again.
    assert_eq!(sounds.index(SYNTH, &[]), Ok(false));
    assert!(!sounds.indexed(SYNTH));
    assert_eq!(sounds.index(SYNTH, &shipped()), Ok(true));
    assert!(sounds.indexed(SYNTH));
    sounds.save(&sound("Rubber", "bass", &[]), b"one").unwrap();

    let listed = sounds.list();
    let ids: Vec<&str> = listed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "rubber",
            "clap-test-synth-preset-0",
            "clap-test-synth-preset-1"
        ]
    );
    assert_eq!(
        listed[1].1,
        Sound {
            name: "Sub One".into(),
            plugin: SYNTH.into(),
            role: "Basses".into(),
            tags: vec!["preset".into()],
            author: String::new(),
        }
    );
    assert_eq!(
        sounds.source("clap-test-synth-preset-0"),
        Ok(Source::Preset("factory/Basses/Sub One".into()))
    );
    for id in [
        "clap-test-synth-preset-2",
        "clap-test-synth-preset-x",
        "other-preset-0",
    ] {
        assert!(sounds.source(id).is_err(), "{id}");
    }
    // The list is kept as it was first written: an id keeps its sound.
    let reordered: Vec<Preset> = shipped().into_iter().rev().collect();
    assert_eq!(sounds.index(SYNTH, &reordered), Ok(false));
    assert_eq!(
        sounds.source("clap-test-synth-preset-1"),
        Ok(Source::Preset("factory/Init".into()))
    );

    // A preset is loaded by the plugin itself.
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let outside = engine(dir, loaded.clone());
    put(&outside, TrackId(0), "clap-test-synth-preset-0").unwrap();
    assert_eq!(
        *loaded.lock().unwrap(),
        [(TrackId(0), b"factory/Basses/Sub One".to_vec())]
    );
}

#[test]
fn sound_integrity_plugin_and_patch_names_cannot_shadow_presets() {
    let dir = home("preset-names");
    let library = Sounds::at(&dir);
    let first = "clap:org.example-synth";
    let second = "clap:org.example.synth";
    assert_eq!(library.index(first, &shipped()), Ok(true));
    assert_eq!(library.index(second, &shipped()), Ok(true));
    let first_id = library
        .list()
        .into_iter()
        .find(|(_, sound)| sound.plugin == first)
        .unwrap()
        .0;
    let original = library.source(&first_id).unwrap();
    let saved = library
        .save(&sound(&first_id, "bass", &[]), b"user patch")
        .unwrap();
    assert_eq!(library.source(&first_id), Ok(original));
    let listed = library.list();
    let ids: std::collections::BTreeSet<_> = listed.iter().map(|(id, _)| id).collect();
    assert_eq!(ids.len(), listed.len());
    assert_eq!(
        library.source(&saved),
        Ok(Source::State(b"user patch".to_vec()))
    );
    for (id, patch) in listed {
        if patch.plugin == first || patch.plugin == second {
            assert!(matches!(library.source(&id), Ok(Source::Preset(_))));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_preexisting_saved_sound_and_a_new_long_plugin_keep_their_ids() {
    let dir = home("legacy-collision");
    let library = Sounds::at(&dir);
    let legacy = "clap-test-synth-preset-0";
    // A user patch written before factory IDs were reserved.
    let sounds = dir.join("sounds");
    std::fs::create_dir_all(&sounds).unwrap();
    std::fs::write(
        sounds.join(format!("{legacy}.json")),
        serde_json::to_vec(&sound(legacy, "bass", &[])).unwrap(),
    )
    .unwrap();
    std::fs::write(sounds.join(format!("{legacy}.state")), b"old state").unwrap();
    library.index(SYNTH, &shipped()).unwrap();
    let explicit = format!("preset:{legacy}");
    assert!(
        library
            .list()
            .iter()
            .any(|(id, s)| id == &explicit && s.name == "Sub One")
    );
    assert_eq!(
        library.source(legacy),
        Ok(Source::State(b"old state".to_vec()))
    );
    assert_eq!(
        library.source(&explicit),
        Ok(Source::Preset(shipped()[0].id.clone()))
    );

    let prefix = "lv2:x".repeat(90);
    for suffix in ["first", "second"] {
        let plugin = format!("{prefix}{suffix}");
        assert_eq!(library.index(&plugin, &shipped()), Ok(true));
        assert!(library.indexed(&plugin));
        assert_eq!(library.index(&plugin, &shipped()), Ok(false));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// ─── keeping and loading through the engine ───────────────────────────────────

/// Two presets the test synth ships with.
fn shipped() -> Vec<Preset> {
    vec![
        Preset {
            id: "factory/Basses/Sub One".into(),
            name: "Sub One".into(),
            category: Some("Basses".into()),
        },
        Preset {
            id: "factory/Init".into(),
            name: "Init".into(),
            category: None,
        },
    ]
}

/// What was put into which track's instrument.
type Loaded = Arc<Mutex<Vec<(TrackId, Vec<u8>)>>>;

/// An engine that hands out `state`, sounds like a held low note, and
/// records what is loaded.
fn engine(dir: PathBuf, loaded: Loaded) -> Outside {
    Outside {
        ears: Arc::new(|at, seconds| {
            assert_eq!(at, ListenPoint::Track(TrackId(0)));
            Ok(heard(seconds, |t| [sine(110.0, 0.3, t); 2]))
        }),
        state: Arc::new(|track, _, _| match track {
            TrackId(0) => Ok(b"patch".to_vec()),
            other => Err(format!("{other} runs no plugin")),
        }),
        set_state: Arc::new({
            let loaded = loaded.clone();
            move |track, _, state, _| {
                loaded.lock().unwrap().push((track, state));
                Ok(())
            }
        }),
        presets: Arc::new(|_, _| Ok(shipped())),
        load_preset: Arc::new(move |track, _, id, _| {
            loaded.lock().unwrap().push((track, id.into_bytes()));
            Ok(())
        }),
        ..Outside::new(None, dir).without_provider()
    }
}

#[test]
fn saving_a_stopped_instrument_tags_its_saved_patch() {
    use super::engine_tests::{SINE, fixtures, sine_entry, sine_state};

    let Some((_, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let dir = home("offline-tags");
    let mut outside = engine(dir.clone(), Arc::new(Mutex::new(Vec::new())));
    outside.state = Arc::new(|_, _, _| Ok(sine_state(0.25, 0.0)));
    outside.ears = Arc::new(|_, _| panic!("the stopped track cannot supply the audition"));
    let patch = Sound {
        plugin: SINE.into(),
        ..sound("Tone", "lead", &["personal", "Mono"])
    };
    let id = keep(&outside, &registry, false, TrackId(0), patch).unwrap();
    let library = Sounds::at(&dir);
    assert_eq!(
        library.source(&id),
        Ok(Source::State(sine_state(0.25, 0.0)))
    );
    let tags = &library.list()[0].1.tags;
    assert!(tags.iter().any(|t| t == "personal"));
    assert!(tags.iter().any(|t| t == "sustained"), "{tags:?}");
    assert!(tags.iter().any(|t| t == "dark"), "{tags:?}");
    assert_eq!(
        tags.iter()
            .filter(|t| t.eq_ignore_ascii_case("mono"))
            .count(),
        1
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_kept_sound_holds_the_plugin_state_and_what_was_heard() {
    let dir = home("engine");
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let outside = engine(dir.clone(), loaded.clone());
    let registry = Registry::default();
    // Without an offline instrument, a playing track supplies the tags.
    let id = keep(
        &outside,
        &registry,
        true,
        TrackId(0),
        sound("Rubber", "bass", &["round", "Dark"]),
    )
    .unwrap();
    let sounds = Sounds::at(&dir);
    assert_eq!(sounds.source(&id), Ok(Source::State(b"patch".to_vec())));
    assert_eq!(
        sounds.list()[0].1.tags,
        ["round", "Dark", "low", "sustained", "mono"]
    );
    // Stopped: nothing is heard, so only the given tags.
    let quiet = keep(
        &outside,
        &registry,
        false,
        TrackId(0),
        sound("Quiet", "bass", &["round"]),
    )
    .unwrap();
    let kept = sounds.list();
    assert_eq!(
        kept.iter().find(|(id, _)| *id == quiet).unwrap().1.tags,
        ["round"]
    );
    // No plugin, no sound.
    let why = keep(
        &outside,
        &registry,
        true,
        TrackId(7),
        sound("None", "bass", &[]),
    )
    .unwrap_err();
    assert_eq!(why, "track 7 runs no plugin");
    assert_eq!(sounds.list().len(), 2);

    put(&outside, TrackId(3), &id).unwrap();
    assert_eq!(*loaded.lock().unwrap(), [(TrackId(3), b"patch".to_vec())]);
    assert!(put(&outside, TrackId(3), "nothing").is_err());
    assert_eq!(loaded.lock().unwrap().len(), 1);
}

// ─── the tools ────────────────────────────────────────────────────────────────

fn cmds(list: Value) -> Vec<Command> {
    serde_json::from_value(list).unwrap()
}

/// The Bassist's track 0 with a synth, the Drummer's track 1 with another
/// plugin and a parameter of it locked, and track 2 without an instrument.
fn rig() -> Session {
    let tx = Transaction {
        author: Author::User,
        label: "rig".into(),
        at: At::Now,
        cmds: cmds(json!([
            { "cmd": "add_track", "name": "Bass", "role": "bass" },
            { "cmd": "set_instrument", "track": 0, "plugin": SYNTH },
            { "cmd": "set_param", "track": 0, "plugin": SYNTH, "id": 7, "value": 0.3 },
            { "cmd": "add_track", "name": "Drums", "role": "drums" },
            { "cmd": "set_instrument", "track": 1, "plugin": "clap:drums" },
            { "cmd": "lock", "target": { "kind": "param", "id": { "track": 1, "id": 4 } } },
            { "cmd": "add_track", "name": "Empty", "role": "other" },
            { "cmd": "set_owner", "track": 0, "owner": "Bassist" },
            { "cmd": "set_owner", "track": 1, "owner": "Drummer" },
        ])),
    };
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

fn tool(stage: &mut Stage, name: &str, args: Value) -> (bool, String) {
    let library = [
        (
            "rubber-bass".to_string(),
            sound("Rubber Bass", "bass", &["round"]),
        ),
        (
            "tin-lead".to_string(),
            Sound {
                plugin: "vst3:gone".into(),
                ..sound("Tin Lead", "lead", &[])
            },
        ),
    ];
    let plugins = [SYNTH, "clap:drums"].map(|key| PluginInfo {
        key: key.into(),
        name: "Test Synth".into(),
        vendor: "Kapellmeister".into(),
        instrument: true,
        midi_effect: false,
    });
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &plugins,
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &library,
        projects: None,
    };
    let call = ToolCall {
        id: "c".into(),
        name: name.into(),
        args,
    };
    let result = run_tool(stage, &world, &call);
    (result.ok, result.content)
}

#[test]
fn both_roles_have_the_sound_tools() {
    for tools in [producer_tools(), player_tools()] {
        for name in ["find_sounds", "save_sound", "load_sound"] {
            assert!(tools.iter().any(|t| t.name == name), "{name} is missing");
        }
    }
}

#[test]
fn saving_a_sound_is_staged_for_after_the_turn() {
    let mut stage = Stage::for_player(rig(), "Drummer");
    // Any track's sound may be kept: it is only read.
    let args =
        json!({ "track": 0, "name": "Rubber", "role": "bass", "tags": ["round", " ", "dub"] });
    let (ok, text) = tool(&mut stage, "save_sound", args);
    assert!(ok && text.contains("once this turn is over"), "{text}");
    assert!(stage.cmds.is_empty());
    assert_eq!(
        stage.effects,
        [Effect::SaveSound {
            track: TrackId(0),
            instance: Some(
                stage
                    .session
                    .project
                    .instrument(TrackId(0))
                    .unwrap()
                    .instance()
            ),
            sound: Sound {
                author: "Drummer".into(),
                ..sound("Rubber", "bass", &["round", "dub"])
            },
        }]
    );
    for (track, why) in [(2, "track 2 has no instrument"), (9, "there is no track 9")] {
        let args = json!({ "track": track, "name": "X", "role": "bass", "tags": [] });
        let (ok, text) = tool(&mut stage, "save_sound", args);
        assert!(!ok && text.contains(why), "{text}");
    }
    assert_eq!(stage.effects.len(), 1);
    let (ok, found) = tool(&mut stage, "find_sounds", json!({ "query": "round" }));
    assert!(
        ok && found.contains("rubber-bass  \"Rubber Bass\" (Test Synth): bass; round"),
        "{found}"
    );
}

#[test]
fn loading_a_sound_resets_the_instrument_and_waits_for_the_turn() {
    let mut stage = Stage::new(rig(), Author::Agent(PRODUCER.into()));
    // Track 2 has no instrument yet: it gets the sound's plugin.
    let (ok, text) = tool(
        &mut stage,
        "load_sound",
        json!({ "track": 2, "sound": "rubber-bass" }),
    );
    assert!(ok, "{text}");
    let on = |stage: &Stage, track: usize| stage.session.project.tracks[track].instrument.clone();
    assert_eq!(on(&stage, 2).unwrap().plugin, SYNTH);
    assert_eq!(
        stage.effects,
        [Effect::LoadSound {
            track: TrackId(2),
            plugin: SYNTH.into(),
            id: "rubber-bass".into(),
        }]
    );
    for (args, why) in [
        (
            json!({ "track": 2, "sound": "nothing" }),
            "there is no sound nothing",
        ),
        (
            json!({ "track": 9, "sound": "rubber-bass" }),
            "there is no track 9",
        ),
        (json!({ "track": 2, "sound": "tin-lead" }), "vst3:gone"),
    ] {
        let (ok, text) = tool(&mut stage, "load_sound", args);
        assert!(!ok && text.contains(why), "{text}");
    }
    assert_eq!(stage.effects.len(), 1);

    // On its own track a player may; the values set by hand go, so that the
    // loaded sound is not painted over.
    let mut bassist = Stage::for_player(rig(), "Bassist");
    assert!(!on(&bassist, 0).unwrap().params.is_empty());
    let (ok, text) = tool(
        &mut bassist,
        "load_sound",
        json!({ "track": 0, "sound": "rubber-bass" }),
    );
    assert!(ok, "{text}");
    assert_eq!(on(&bassist, 0).unwrap().plugin, SYNTH);
    assert!(on(&bassist, 0).unwrap().params.is_empty());
    assert_eq!(bassist.cmds.len(), 2);
    // Not on another player's track, and nothing is left half done.
    let (ok, text) = tool(
        &mut bassist,
        "load_sound",
        json!({ "track": 1, "sound": "rubber-bass" }),
    );
    assert!(!ok && text.contains("not yours"), "{text}");
    assert_eq!((bassist.cmds.len(), bassist.effects.len()), (2, 1));
    // A locked parameter keeps its instrument, whoever asks.
    let mut drummer = Stage::for_player(rig(), "Drummer");
    assert!(drummer.session.project.is_locked(LockTarget::Param {
        track: TrackId(1),
        id: 4
    }));
    let (ok, text) = tool(
        &mut drummer,
        "load_sound",
        json!({ "track": 1, "sound": "rubber-bass" }),
    );
    assert!(!ok && text.contains("locked"), "{text}");
    assert_eq!(on(&drummer, 1).unwrap().plugin, "clap:drums");
    assert!(drummer.cmds.is_empty() && drummer.effects.is_empty());
}

#[test]
fn a_turn_keeps_and_replaces_the_same_instrument_in_separate_steps() {
    let save = || {
        (
            "save_sound",
            json!({ "track": 0, "name": "Mine", "role": "lead", "tags": [] }),
        )
    };
    let load = || ("load_sound", json!({ "track": 0, "sound": "rubber-bass" }));
    for [first, second] in [[save(), load()], [load(), save()]] {
        let mut stage = Stage::for_player(rig(), "Bassist");
        assert!(tool(&mut stage, first.0, first.1).0);
        let before = (stage.cmds.len(), stage.effects.clone());
        let (ok, why) = tool(&mut stage, second.0, second.1);
        assert!(!ok && why.contains("separate turns"), "{why}");
        assert_eq!((stage.cmds.len(), stage.effects), before);
    }
}

// ─── a whole turn ─────────────────────────────────────────────────────────────

#[test]
fn a_turn_that_only_keeps_a_sound_still_carries_it_out() {
    let conductor = spawn(rig(), Box::new(|_| true)).0;
    let args = json!({ "track": 0, "name": "Rubber", "role": "bass", "tags": [] });
    let mut backend =
        MockBackend::scripted([Ok(calls(&[("save_sound", args)])), Ok(says("Kept it."))]);
    let outcome = prompt_turn(
        &mut backend,
        &conductor,
        &[],
        &Outside::new(None, "/nonexistent".into()),
        &mut Memory::default(),
        "keep this bass",
        &Default::default(),
    );
    assert!(outcome.applied);
    assert!(matches!(
        outcome.effects.as_slice(),
        [Effect::SaveSound { .. }]
    ));
}

#[test]
fn a_turn_can_save_the_instrument_it_installs() {
    let conductor = spawn(rig(), Box::new(|_| true)).0;
    let track = TrackId(2);
    let args = json!({ "track": 2, "name": "New", "role": "bass", "tags": [] });
    let mut backend = MockBackend::scripted([
        Ok(calls(&[
            ("set_instrument", json!({ "track": 2, "plugin": SYNTH })),
            ("save_sound", args),
        ])),
        Ok(says("Kept it.")),
    ]);
    let installed = [PluginInfo {
        key: SYNTH.into(),
        name: "Test Synth".into(),
        vendor: String::new(),
        instrument: true,
        midi_effect: false,
    }];
    let outcome = prompt_turn(
        &mut backend,
        &conductor,
        &installed,
        &Outside::new(None, "/nonexistent".into()),
        &mut Memory::default(),
        "install and keep this synth",
        &Default::default(),
    );
    assert!(outcome.applied, "{:?}", outcome.lines);
    let committed = conductor
        .view()
        .session
        .project
        .instrument(track)
        .unwrap()
        .instance();
    assert!(
        matches!(outcome.effects.as_slice(), [Effect::SaveSound { instance: Some(owner), .. }] if *owner == committed)
    );
}

#[test]
fn the_band_leader_keeps_and_loads_sounds_once_a_turn_has_landed() {
    let dir = home("leader");
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut outside = engine(dir.clone(), loaded.clone());
    let set_state = outside.set_state.clone();
    let (observed, entered) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let gate = Mutex::new(gate);
    outside.set_state = Arc::new(move |track, plugin, state, epoch| {
        observed
            .send((track, state.clone()))
            .map_err(|e| e.to_string())?;
        if track == TrackId(2) && state == b"patch" {
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
        }
        set_state(track, plugin, state, epoch)
    });
    let mut session = rig();
    Arc::make_mut(&mut session.project.tracks[0]).owner = None;
    let conductor = spawn(session, Box::new(|_| true)).0;
    // A model is made for each turn: the first keeps the sound, the next
    // loads it.
    let turn = Arc::new(AtomicU32::new(0));
    let models: Models = Arc::new(move |_, _| {
        let keeps = [
            Ok(calls(&[(
                "save_sound",
                json!({ "track": 0, "name": "Rubber", "role": "bass", "tags": ["round"] }),
            )])),
            Ok(says("Kept it.")),
        ];
        let loads = [
            Ok(calls(&[
                ("load_sound", json!({ "track": 2, "sound": "rubber" })),
                ("load_sound", json!({ "track": 2, "sound": "bright" })),
                ("load_sound", json!({ "track": 0, "sound": "bright" })),
            ])),
            Ok(says("Loaded it.")),
        ];
        let script = match turn.fetch_add(1, Ordering::Relaxed) {
            0 => keeps,
            _ => loads,
        };
        Model {
            backend: Box::new(MockBackend::scripted(script)),
            name: "scripted".into(),
            note: None,
            mock: false,
        }
    });
    // The sound's plugin is installed here.
    let installed = Registry::with(vec![Entry {
        key: SYNTH.into(),
        format: Format::Clap,
        path: "/nonexistent/test.clap".into(),
        desc: PluginDesc {
            name: "Test Synth".into(),
            is_instrument: true,
            ..PluginDesc::default()
        },
    }]);
    let agents = agent::spawn_with(conductor.clone(), installed, models, outside);
    let said = |text: &str| agents.status(|s| s.lines.iter().any(|l| l.text.contains(text)));
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !done() {
            let lines = agents.status(|s| s.lines.clone());
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "no {what}: {lines:#?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    agents.prompt("keep the bass sound");
    until("kept sound", &|| {
        said("Kept the sound of track 0 as \"Rubber\" (rubber).")
    });
    assert_eq!(
        Sounds::at(&dir).source("rubber"),
        Ok(Source::State(b"patch".to_vec()))
    );

    // The library is read when a turn begins, so the next one finds it.  No
    // engine runs here: the test says that the plugin has started.
    Sounds::at(&dir)
        .save(&sound("Bright", "lead", &[]), b"bright")
        .unwrap();
    let started = Arc::new(Parameters::new(SYNTH.into(), Vec::new()));
    conductor
        .shared()
        .publish_controls([(TrackId(2), started.clone()), (TrackId(0), started)].into_iter());
    agents.prompt("put the sounds on the tracks");
    // While the first load is held, only the other track can enter its plugin.
    let mut started: Vec<_> = (0..2)
        .map(|_| {
            entered
                .recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|e| {
                    panic!(
                        "load did not enter: {e}: {:?}",
                        agents.status(|s| s.lines.clone())
                    )
                })
        })
        .collect();
    started.sort();
    assert_eq!(
        started,
        [
            (TrackId(0), b"bright".to_vec()),
            (TrackId(2), b"patch".to_vec())
        ]
    );
    assert!(matches!(
        entered.recv_timeout(Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    release.send(()).unwrap();
    until("ordered loads", &|| {
        said("Loaded the sound bright on track 2.")
    });
    let sequence: Vec<_> = loaded
        .lock()
        .unwrap()
        .iter()
        .filter(|(track, _)| *track == TrackId(2))
        .map(|(_, state)| state.clone())
        .collect();
    assert_eq!(sequence, [b"patch".to_vec(), b"bright".to_vec()]);
    let view = conductor.view();
    let instrument = view.session.project.tracks[2].instrument.as_ref();
    assert_eq!(instrument.unwrap().plugin, SYNTH);
    // The synth runs now, so the presets it ships with were listed as well.
    until("presets", &|| said("Found 2 presets of Test Synth"));
    let library = Sounds::at(&dir).list();
    assert!(
        library
            .iter()
            .any(|(id, s)| id == "clap-test-synth-preset-0" && s.name == "Sub One")
    );
}

// ─── a real plugin ────────────────────────────────────────────────────────────

/// The test plugin through a real helper process: the preset it ships with
/// joins the library, is found by a word, and is loaded by the plugin
/// itself.  Skipped when the helper is not built.
#[test]
fn a_real_plugins_preset_joins_the_library_and_loads() {
    use super::engine_tests::{SINE, sine_rig};
    use crate::engine::supervisor::SlotKey;
    let Some(rig) = sine_rig() else {
        return;
    };
    let slot = SlotKey::Instrument { track: TrackId(0) };
    let presets = rig.supervisor.slot_presets(slot).expect("presets");
    let dir = home("real");
    let sounds = Sounds::at(&dir);
    assert_eq!(sounds.index(SINE, &presets), Ok(true), "{presets:?}");
    let installed = [PluginInfo {
        key: SINE.into(),
        name: "KM Test Sine".into(),
        vendor: "Kapellmeister".into(),
        instrument: true,
        midi_effect: false,
    }];
    let found = rows(&sounds.list(), &installed, Some("quiet"));
    assert_eq!(
        found,
        ["clap-kapellmeister-test-sine-preset-0  \"Quiet\" (KM Test Sine): lead; preset"]
    );

    // The preset turns the gain down to a quarter: the plugin's state says so.
    let quiet = [0.25f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
    assert_ne!(rig.supervisor.slot_state(slot).unwrap(), quiet);
    let outside = Outside::new(Some(rig.supervisor.clone()), dir);
    put(
        &outside,
        TrackId(0),
        "clap-kapellmeister-test-sine-preset-0",
    )
    .unwrap();
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet);
}

#[test]
fn sound_integrity_incomplete_writes_stay_out_of_the_library() {
    let dir = home("partial-write");
    let store = dir.join("sounds");
    std::fs::create_dir_all(store.join("tone.state")).unwrap();
    let library = Sounds::at(&dir);
    let result = library.save(&sound("Tone", "lead", &[]), b"patch");
    let listed = library.list();
    assert!(
        listed.iter().all(|(id, _)| library.source(id).is_ok()),
        "save returned {result:?} but listed {listed:?}"
    );
    std::fs::write(store.join("orphan.state"), b"no description").unwrap();
    assert!(library.source("orphan").is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sound_integrity_pending_work_cannot_save_or_load_a_replacement_instrument() {
    use super::engine_tests::sine_rig;
    let Some(rig) = sine_rig() else { return };
    let dir = home("replaced-instrument");
    let library = Sounds::at(&dir);
    let outside = Outside::new(Some(rig.supervisor.clone()), dir.clone());
    let track = TrackId(0);
    // The queued request named the VST3. The CLAP on this track accepts the same state bytes.
    let patch = Sound {
        plugin: "vst3:4B4D544553542053494E452056535433".into(),
        ..sound("Tone", "lead", &[])
    };
    let before = rig.supervisor.state(track).unwrap();
    let quiet = [0.25f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
    assert_ne!(before, quiet);
    let id = library.save(&patch, &quiet).unwrap();
    let captured = keep(&outside, &Registry::default(), false, track, patch);
    let loaded = put(&outside, track, &id);
    let unchanged = rig.supervisor.state(track).unwrap() == before;
    assert!(
        captured.is_err() && loaded.is_err() && unchanged,
        "save={captured:?}, load={loaded:?}, original patch preserved={unchanged}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sound_readiness_rejects_a_stale_control_bank_and_an_unstarted_plugin() {
    let conductor = spawn(rig(), Box::new(|_| true)).0;
    let controls = Arc::new(Parameters::new(SYNTH.into(), vec![]));
    conductor
        .shared()
        .publish_controls([(TrackId(1), controls.clone())].into_iter());
    let ready =
        |track| agent::wait_for_instrument(&conductor, TrackId(track), SYNTH, Duration::ZERO);
    assert!(ready(1).unwrap_err().contains("clap:drums"));
    assert!(ready(0).unwrap_err().contains("did not start"));
    conductor
        .shared()
        .publish_controls([(TrackId(0), controls)].into_iter());
    ready(0).unwrap();
}

/// Track 0's engine refuses the guard while its old control bank is still
/// published. The drums on track 1 mark the next scan, so repeated requests
/// for the old bank are observable without guessing when the leader woke up.
fn preset_index_recovers_on(replacement: TrackId) {
    let dir = home("index-retry");
    let known = |plugin: &str| Arc::new(Parameters::new(plugin.into(), Vec::new()));
    let old = known(SYNTH);
    let drums = known("clap:drums");
    let setup = Transaction {
        author: Author::User,
        label: "second synth".into(),
        at: At::Now,
        cmds: vec![Command::SetInstrument {
            track: TrackId(2),
            plugin: Some(SYNTH.into()),
        }],
    };
    let session = apply_tx(rig(), &setup, 0).unwrap().session;
    let conductor = spawn(session, Box::new(|_| true)).0;
    let shared = conductor.shared();
    shared.publish_controls([(TrackId(0), old.clone()), (TrackId(1), drums.clone())].into_iter());

    let (observed, calls) = crossbeam_channel::bounded(1);
    let stale = old.clone();
    let engine = conductor.clone();
    let outside = Outside {
        presets: Arc::new(move |track, plugin| {
            let bank = engine
                .shared()
                .controls(track, plugin)
                .ok_or("wrong plugin")?;
            observed
                .send((track, plugin.to_owned()))
                .map_err(|e| e.to_string())?;
            if Arc::ptr_eq(&bank, &stale) {
                return Err("instrument changed before preset discovery".into());
            }
            Ok(shipped())
        }),
        ..Outside::new(None, dir.clone()).without_provider()
    };
    let _agents = agent::spawn_with(
        conductor.clone(),
        Registry::with(Vec::new()),
        agent::models(true),
        outside,
    );
    let next = || {
        calls
            .recv_timeout(Duration::from_secs(5))
            .expect("no preset discovery")
    };
    assert_eq!(next(), (TrackId(0), SYNTH.into()));
    assert_eq!(next(), (TrackId(1), "clap:drums".into()));
    let sounds = Sounds::at(&dir);
    assert!(!sounds.indexed(SYNTH));

    let mut banks = vec![(TrackId(1), drums), (replacement, known(SYNTH))];
    if replacement != TrackId(0) {
        banks.push((TrackId(0), old));
    }
    shared.publish_controls(banks.into_iter());
    assert_eq!(next(), (replacement, SYNTH.into()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sounds.indexed(SYNTH) {
        assert!(
            Instant::now() < deadline,
            "the fresh synth's presets were not indexed"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        sounds
            .list()
            .iter()
            .any(|(_, sound)| sound.plugin == SYNTH && sound.name == "Sub One")
    );
}

#[test]
fn preset_index_retries_a_new_bank_on_the_same_track() {
    preset_index_recovers_on(TrackId(0));
}

#[test]
fn preset_index_failure_on_one_track_does_not_mask_a_second_instance() {
    preset_index_recovers_on(TrackId(2));
}
