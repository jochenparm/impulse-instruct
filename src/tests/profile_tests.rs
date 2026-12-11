// ─── tests/profile_tests.rs ───────────────────────────────────────────────────
// What agents know about a plugin: which parameters a model is shown, how
// its answer becomes a profile, where profiles are kept, and what a turn is
// told.  No network.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use km_ipc::wire::ParamInfo;
use serde_json::{Value, json};

use crate::agent::profile::{
    CHUNK, Entry, Group, MOVED, Profile, Profiles, listing, moved, notes, render, worth,
    write_profile,
};
use crate::agent::tools::{PluginInfo, Stage, World, run_tool};
use crate::agent::{Memory, Outside, PRODUCER, jam, prompt_turn};
use crate::command::digest::describe;
use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::conductor::spawn;
use crate::engine::params::Parameters;
use crate::llm::chat::{Item, ToolCall};
use crate::llm::mock::{MockBackend, calls, says};
use crate::model::InsertId;

const SYNTH: &str = "clap:test.synth";

fn param(id: u32, group: &str, name: &str, max: f64, unit: &str) -> ParamInfo {
    ParamInfo {
        id,
        name: name.into(),
        group: group.into(),
        min: 0.0,
        max,
        default: 0.0,
        value: 0.0,
        unit: unit.into(),
        steps: 0,
        automatable: true,
        assumed: false,
    }
}

fn synth() -> Vec<ParamInfo> {
    vec![
        param(1, "Osc 1", "Pitch", 24.0, "semitones"),
        ParamInfo {
            steps: 3,
            ..param(2, "Osc 1", "Shape", 3.0, "")
        },
        param(7, "Filter", "Cutoff", 20000.0, "Hz"),
        param(8, "Filter", "Resonance", 1.0, ""),
        param(20, "", "MIDI CC 20", 127.0, ""),
        param(21, "", " ", 1.0, ""),
        param(22, "", "Unused 3", 1.0, ""),
        param(30, "Amp", "Release", 10.0, "s"),
    ]
}

/// A folder of its own for one test's files.
fn home(test: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "km-profile-test-{}-{test}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn written(summary: &str, groups: Value) -> Value {
    json!({ "summary": summary, "groups": groups })
}

fn opening(backend: &MockBackend, round: usize) -> &str {
    match &backend.seen[round][0] {
        Item::User(text) => text,
        other => panic!("not an opening: {other:?}"),
    }
}

// ─── what the model reads ─────────────────────────────────────────────────────

#[test]
fn placeholders_are_left_out_of_what_the_model_reads() {
    let params = synth();
    let shown = worth(&params);
    let ids: Vec<u32> = shown.iter().map(|p| p.id).collect();
    assert_eq!(ids, [1, 2, 7, 8, 30]);
    assert_eq!(
        listing(&shown),
        "id | group | name | range | steps | default\n\
         1 | Osc 1 | Pitch | 0..24 semitones | continuous | 0\n\
         2 | Osc 1 | Shape | 0..3 | 3 | 0\n\
         7 | Filter | Cutoff | 0..20000 Hz | continuous | 0\n\
         8 | Filter | Resonance | 0..1 | continuous | 0\n\
         30 | Amp | Release | 0..10 s | continuous | 0\n"
    );
}

// ─── the model's answer ───────────────────────────────────────────────────────

#[test]
fn a_profile_is_checked_against_the_plugin() {
    let answer = written(
        "  A two-oscillator subtractive synth.  ",
        json!([
            { "role": "Filter", "params": [
                { "id": 7, "what": "Opens the filter: brighter." },
                { "id": 99, "what": "Not a parameter of this plugin." },
                { "id": 20, "what": "A placeholder it was never shown." },
            ] },
            { "role": "filter", "params": [
                { "id": 8, "what": " Rings at the cutoff. " },
                { "id": 7, "what": "Named twice." },
            ] },
            { "role": "Nothing here", "params": [ { "id": 98, "what": "?" } ] },
            { "role": "Amp", "params": [ { "id": 30, "what": "How long a note fades." } ] },
        ]),
    );
    let mut backend = MockBackend::scripted([Ok(calls(&[("write_profile", answer)]))]);
    let profile = write_profile(&mut backend, SYNTH, "Test Synth", &synth()).unwrap();
    let entry = |id, name: &str, what: &str| Entry {
        id,
        name: name.into(),
        what: what.into(),
    };
    assert_eq!(
        profile,
        Profile {
            plugin: SYNTH.into(),
            name: "Test Synth".into(),
            summary: "A two-oscillator subtractive synth.".into(),
            groups: vec![
                Group {
                    role: "Filter".into(),
                    params: vec![
                        entry(7, "Cutoff", "Opens the filter: brighter."),
                        entry(8, "Resonance", "Rings at the cutoff."),
                    ],
                },
                Group {
                    role: "Amp".into(),
                    params: vec![entry(30, "Release", "How long a note fades.")],
                },
            ],
        }
    );
    // One call, with the whole list and a number to aim for.
    assert_eq!(backend.seen.len(), 1);
    let asked = opening(&backend, 0);
    assert!(asked.starts_with("Plugin: Test Synth\nChoose at most 40 parameters.\n\nid | group"));
    assert!(asked.contains("7 | Filter | Cutoff") && !asked.contains("MIDI CC 20"));
}

#[test]
fn a_big_plugin_is_read_in_parts_and_put_together() {
    let params: Vec<ParamInfo> = (0..(2 * CHUNK as u32 + 100))
        .map(|id| param(id, "Bank", &format!("Knob {id}"), 1.0, ""))
        .collect();
    let part = |summary: &str, id: u32| {
        Ok(calls(&[(
            "write_profile",
            written(
                summary,
                json!([{ "role": "Knobs", "params": [{ "id": id, "what": "Turns." }] }]),
            ),
        )]))
    };
    // The second part names a parameter of the first: not one it was shown.
    let mut backend = MockBackend::scripted([
        part("Many knobs.", 5),
        part("Second part.", 5),
        part("Third part.", 2 * CHUNK as u32 + 1),
    ]);
    let profile = write_profile(&mut backend, SYNTH, "Knobs", &params).unwrap();
    assert_eq!(backend.seen.len(), 3);
    assert_eq!(profile.summary, "Many knobs.");
    let ids: Vec<u32> = profile.groups[0].params.iter().map(|e| e.id).collect();
    assert_eq!(
        (profile.groups.len(), ids),
        (1, vec![5, 2 * CHUNK as u32 + 1])
    );
    for round in 0..3 {
        let asked = opening(&backend, round);
        assert!(asked.contains("Choose at most 13 parameters."), "{asked}");
    }
    let last = opening(&backend, 2);
    assert_eq!(last.lines().filter(|l| l.contains("| Bank |")).count(), 100);
}

#[test]
fn no_profile_without_a_usable_answer() {
    // The model talks instead of handing one in.
    let mut chatty = MockBackend::scripted([Ok(says("It is a synth."))]);
    let why = write_profile(&mut chatty, SYNTH, "Test Synth", &synth()).unwrap_err();
    assert!(why.contains("did not hand in a profile"), "{why}");
    // Nothing it names exists.
    let invented = written(
        "?",
        json!([{ "role": "X", "params": [{ "id": 500, "what": "?" }] }]),
    );
    let mut wrong = MockBackend::scripted([Ok(calls(&[("write_profile", invented)]))]);
    let why = write_profile(&mut wrong, SYNTH, "Test Synth", &synth()).unwrap_err();
    assert!(why.contains("named no parameter this plugin has"), "{why}");
    // An answer of the wrong shape.
    let mut shapeless =
        MockBackend::scripted([Ok(calls(&[("write_profile", json!({ "groups": 3 }))]))]);
    assert!(write_profile(&mut shapeless, SYNTH, "Test Synth", &synth()).is_err());
    // A plugin without parameters is not worth a call.
    let mut unused = MockBackend::scripted([]);
    let placeholders = [param(20, "", "MIDI CC 20", 127.0, "")];
    let why = write_profile(&mut unused, SYNTH, "Test Synth", &placeholders).unwrap_err();
    assert!(why.contains("no parameters"), "{why}");
    assert!(unused.seen.is_empty());
}

// ─── what an agent is shown ───────────────────────────────────────────────────

fn filter_profile() -> Profile {
    Profile {
        plugin: SYNTH.into(),
        name: "Test Synth".into(),
        summary: "A subtractive synth.".into(),
        groups: vec![Group {
            role: "Filter".into(),
            params: vec![
                Entry {
                    id: 7,
                    name: "Cutoff".into(),
                    what: "Opens the filter.".into(),
                },
                Entry {
                    id: 8,
                    name: "Resonance".into(),
                    what: String::new(),
                },
            ],
        }],
    }
}

#[test]
fn a_profile_reads_with_ranges_when_the_plugin_runs() {
    let profile = filter_profile();
    assert_eq!(
        render(&profile, None),
        "Test Synth (clap:test.synth): A subtractive synth.\n  Filter:\n    7 Cutoff: Opens the \
         filter.\n    8 Resonance\n"
    );
    assert_eq!(
        render(&profile, Some(&synth())),
        "Test Synth (clap:test.synth): A subtractive synth.\n  Filter:\n    7 Cutoff [0..20000 \
         Hz]: Opens the filter.\n    8 Resonance\n"
    );
}

#[test]
fn a_turn_is_told_each_known_plugin_once() {
    let profiles = Profiles::at(&home("notes"));
    assert_eq!(notes(&[(SYNTH.into(), None)], &profiles), "");
    profiles.save_new(&filter_profile()).unwrap();
    let live = Arc::new(Parameters::new(SYNTH.into(), synth()));
    let plugins = [
        (SYNTH.to_string(), None),
        ("clap:unknown".to_string(), None),
        (SYNTH.to_string(), Some(live)),
    ];
    let text = notes(&plugins, &profiles);
    assert!(
        text.starts_with("\n\nWhat is known about the plugins here"),
        "{text}"
    );
    assert_eq!(text.matches("Test Synth (clap:test.synth)").count(), 1);
    assert!(text.ends_with("    8 Resonance"), "{text}");
    assert!(!text.contains("clap:unknown"));
}

// ─── on disk ──────────────────────────────────────────────────────────────────

#[test]
fn a_profile_is_kept_once_and_never_written_over() {
    let profiles = Profiles::at(&home("keep"));
    assert!(!profiles.has(SYNTH) && profiles.load(SYNTH).is_none());
    let path = profiles.save_new(&filter_profile()).unwrap();
    assert!(
        path.ends_with("profiles/clap_test.synth.json"),
        "{}",
        path.display()
    );
    assert_eq!(profiles.load(SYNTH), Some(filter_profile()));
    // A second one for the same plugin does not replace it.
    let other = Profile {
        summary: "Rewritten.".into(),
        ..filter_profile()
    };
    assert!(profiles.save_new(&other).is_err());
    assert_eq!(profiles.load(SYNTH), Some(filter_profile()));
    // Neither does one replace a file the user broke while editing it.
    std::fs::write(&path, "{ not json").unwrap();
    assert!(profiles.has(SYNTH) && profiles.load(SYNTH).is_none());
    assert!(profiles.save_new(&other).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    // A file the user wrote with less in it still reads.
    std::fs::write(
        &path,
        r#"{"plugin":"clap:test.synth","name":"Mine","summary":"","groups":[{"role":"Main","params":[{"id":7,"name":"Cutoff"}]}]}"#,
    )
    .unwrap();
    assert_eq!(profiles.load(SYNTH).unwrap().groups[0].params[0].what, "");
}

#[test]
fn a_parameter_the_user_moved_joins_the_profile_once() {
    let profiles = Profiles::at(&home("moved"));
    // Without a profile there is nothing to add to.
    assert!(!profiles.touch(SYNTH, 30, "Release"));
    profiles.save_new(&filter_profile()).unwrap();
    assert!(profiles.touch(SYNTH, 30, "Release"));
    assert!(!profiles.touch(SYNTH, 30, "Release"), "already there");
    assert!(!profiles.touch(SYNTH, 7, "Cutoff"), "the profile has it");
    assert!(profiles.touch(SYNTH, 1, "Pitch"));
    let profile = profiles.load(SYNTH).unwrap();
    assert_eq!(profile.groups[0], filter_profile().groups[0]);
    let ids: Vec<u32> = profile.groups[1].params.iter().map(|e| e.id).collect();
    assert_eq!((profile.groups[1].role.as_str(), ids), (MOVED, vec![30, 1]));
}

fn cmds(list: Value) -> Vec<Command> {
    serde_json::from_value(list).unwrap()
}

/// A synth on the Bassist's track 0 with an insert (1), the Drummer's
/// track 2 with another plugin, a bus (3) with an insert (4), and an insert
/// on the master (5).
fn rig() -> Session {
    let tx = Transaction {
        author: Author::User,
        label: "rig".into(),
        at: At::Now,
        cmds: cmds(json!([
            { "cmd": "add_track", "name": "Bass", "role": "bass" },
            { "cmd": "set_instrument", "track": 0, "plugin": SYNTH },
            { "cmd": "add_insert", "strip": { "kind": "track", "track": 0 }, "plugin": "clap:drive", "at": null },
            { "cmd": "add_track", "name": "Drums", "role": "drums" },
            { "cmd": "set_instrument", "track": 2, "plugin": "clap:drums" },
            { "cmd": "add_bus", "name": "Room" },
            { "cmd": "add_insert", "strip": { "kind": "bus", "bus": 3 }, "plugin": "clap:reverb", "at": null },
            { "cmd": "add_insert", "strip": { "kind": "master" }, "plugin": "clap:limiter", "at": null },
            { "cmd": "set_owner", "track": 0, "owner": "Bassist" },
            { "cmd": "set_owner", "track": 2, "owner": "Drummer" },
        ])),
    };
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

#[test]
fn a_log_line_about_a_moved_parameter_names_plugin_and_id() {
    let set =
        cmds(json!([{ "cmd": "set_param", "track": 0, "plugin": SYNTH, "id": 30, "value": 2.5 }]));
    let line = describe(&set[0], &rig().project);
    assert_eq!(moved(&line), Some((SYNTH, 30)), "{line}");
    assert_eq!(moved("set the tempo to 126 BPM"), None);
    assert_eq!(moved("removed 4 notes from clip 1"), None);
}

#[test]
fn a_player_reaches_its_own_plugins_and_the_producer_all() {
    let conductor = spawn(rig(), Box::new(|_| true)).0;
    let view = conductor.view();
    let keys = |player| -> Vec<String> {
        let found = jam::plugins_of(&view.session.project, player, conductor.shared());
        found.into_iter().map(|(plugin, _)| plugin).collect()
    };
    assert_eq!(keys(Some("Bassist")), [SYNTH, "clap:drive"]);
    assert_eq!(keys(Some("Drummer")), ["clap:drums"]);
    assert_eq!(
        keys(None),
        [
            SYNTH,
            "clap:drive",
            "clap:drums",
            "clap:reverb",
            "clap:limiter"
        ]
    );
}

#[test]
fn a_turn_opens_with_what_is_known_about_its_plugins() {
    let dir = home("opening");
    Profiles::at(&dir).save_new(&filter_profile()).unwrap();
    let conductor = spawn(rig(), Box::new(|_| true)).0;
    let mut backend = MockBackend::scripted([Ok(says("Nothing to do."))]);
    prompt_turn(
        &mut backend,
        &conductor,
        &[],
        &Outside::new(None, dir),
        &mut Memory::default(),
        "make the bass darker",
        &AtomicBool::new(false),
    );
    let asked = opening(&backend, 0);
    assert!(asked.contains("The user asks:\nmake the bass darker"));
    assert!(
        asked.ends_with("  Filter:\n    7 Cutoff: Opens the filter.\n    8 Resonance"),
        "{asked}"
    );
}

// ─── parameters of an insert ──────────────────────────────────────────────────

#[test]
fn list_params_reads_an_insert_as_well() {
    let drive = Arc::new(Parameters::new(
        "clap:drive".into(),
        vec![param(4, "", "Drive", 10.0, "dB")],
    ));
    let insert_params = |id| (id == InsertId(1)).then(|| drive.clone());
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &insert_params,
        sounds: &[],
        projects: None,
    };
    let mut stage = Stage::new(rig(), Author::Agent(PRODUCER.into()));
    let mut list = |args: Value| {
        let call = ToolCall {
            id: "c".into(),
            name: "list_params".into(),
            args,
        };
        let result = run_tool(&mut stage, &world, &call);
        (result.ok, result.content)
    };
    let (ok, rows) = list(json!({ "track": null, "insert": 1, "query": null }));
    assert!(ok && rows.contains("4  Drive: 0..10, now 0 dB"), "{rows}");
    let (ok, why) = list(json!({ "track": null, "insert": 4, "query": null }));
    assert!(
        !ok && why.contains("clap:reverb is not running yet"),
        "{why}"
    );
    let (ok, why) = list(json!({ "track": null, "insert": 99, "query": null }));
    assert!(!ok && why.contains("there is no insert 99"), "{why}");
    // A track's instrument as before.
    let (ok, why) = list(json!({ "track": 0, "insert": null, "query": null }));
    assert!(
        !ok && why.contains("clap:test.synth on track 0 is not running yet"),
        "{why}"
    );
}

// ─── against the real model ───────────────────────────────────────────────────

/// One real profile: every parameter of this machine's Surge XT, read by the
/// Producer's model.  Billed: a few cents (held under 5).  Needs
/// OPENAI_API_KEY, the helper and Surge XT in ~/.clap.
#[test]
#[ignore = "bills one real profile (OPENAI_API_KEY from env or .env; needs Surge XT)"]
fn live_profile_of_surge_xt() {
    use crate::config;
    use crate::llm::backend::{HttpBackend, session_spent_usd};

    let (key, params) = super::engine_tests::surge_xt_parameters();
    let cfg = config::get();
    let id = config::role_model(cfg, &cfg.roles.producer, &config::selectable_models());
    let mut backend = HttpBackend::for_model(&id, cfg).expect("a usable Producer model");
    let before = session_spent_usd();
    let profile = write_profile(&mut backend, &key, "Surge XT", &params).expect("a profile");
    let spent = session_spent_usd() - before;
    println!("{}", render(&profile, Some(&params)));
    let entries: Vec<&Entry> = profile.groups.iter().flat_map(|g| &g.params).collect();
    println!(
        "{} of {} parameters shown in {} call(s); {} chosen in {} groups; model {id}: {} input + {} \
         output tokens, ${spent:.4}",
        worth(&params).len(),
        params.len(),
        worth(&params).len().div_ceil(CHUNK),
        entries.len(),
        profile.groups.len(),
        backend.usage.input,
        backend.usage.output
    );
    assert!(entries.len() >= 15, "only {} parameters", entries.len());
    assert!(
        profile.groups.len() >= 3,
        "only {} groups",
        profile.groups.len()
    );
    assert!(!profile.summary.is_empty());
    assert!(entries.iter().all(|e| !e.what.is_empty()));
    assert!(
        entries
            .iter()
            .all(|e| params.iter().any(|p| p.id == e.id && p.name == e.name))
    );
    assert!(spent < 0.05, "one profile cost ${spent:.4}");
}
