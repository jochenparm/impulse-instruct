// ─── tests/turn_tests.rs ──────────────────────────────────────────────────────
// One agent turn (src/agent/turn.rs) and its tools (src/agent/tools.rs),
// driven by a scripted backend.  No network, no conductor.

use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use crate::agent::context;
use crate::agent::tools::{PluginInfo, Stage, World, producer_tools, run_tool};
use crate::agent::turn::{Limits, Turn, TurnEnd, run_turn};
use crate::command::{Author, Command, Created, Session, apply};
use crate::llm::backend::BackendError;
use crate::llm::chat::{Item, Reply, Stop, ToolCall};
use crate::llm::mock::{MockBackend, calls, says};
use crate::llm::tool_schema;
use crate::model::{ClipId, LockTarget, TrackId};

fn producer() -> Author {
    Author::Agent("Producer".into())
}

fn plugins() -> Vec<PluginInfo> {
    vec![
        PluginInfo {
            key: "clap:org.surge-synth-team.surge-xt".into(),
            name: "Surge XT".into(),
            vendor: "Surge Synth Team".into(),
            instrument: true,
            midi_effect: false,
        },
        PluginInfo {
            key: "lv2:urn:example:reverb".into(),
            name: "Hall".into(),
            vendor: "Example".into(),
            instrument: false,
            midi_effect: false,
        },
        PluginInfo {
            key: "clap:octave".into(),
            name: "Octave".into(),
            vendor: "Example".into(),
            instrument: false,
            midi_effect: true,
        },
    ]
}

/// Track 0 with clip 1, both made by the user.
fn one_track() -> Session {
    let mut session = Session::default();
    for cmd in [
        json!({ "cmd": "add_track", "name": "Bass" }),
        json!({ "cmd": "add_clip", "track": 0 }),
    ] {
        let cmd: Command = serde_json::from_value(cmd).unwrap();
        session = apply(session, &cmd, &Author::User, 0).unwrap().0;
    }
    session
}

fn turn_on(base: Session, backend: &mut MockBackend, limits: Limits, cancel: bool) -> Turn {
    let plugins = plugins();
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &plugins,
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    run_turn(
        backend,
        context::PRODUCER,
        &producer_tools(),
        &world,
        Stage::new(base, producer()),
        "The user asks:\nmake a beat".into(),
        limits,
        &AtomicBool::new(cancel),
        &|| None,
        &Default::default(),
    )
}

fn turn(base: Session, backend: &mut MockBackend) -> Turn {
    turn_on(base, backend, Limits::PRODUCER, false)
}

/// The results the model was sent on round `round` (0-based).
fn results_seen(backend: &MockBackend, round: usize) -> Vec<(bool, String)> {
    match backend.seen[round].last() {
        Some(Item::Results(results)) => results.iter().map(|r| (r.ok, r.content.clone())).collect(),
        other => panic!("round {round} did not end in results: {other:?}"),
    }
}

fn kick() -> Value {
    json!({ "start": 0, "len": 240, "pitch": 36, "vel": null, "prob": null, "ratchet": null, "cond": null })
}

// ─── the loop ─────────────────────────────────────────────────────────────────

#[test]
fn a_turn_stages_its_commands_and_tells_the_model_the_new_ids() {
    let mut backend = MockBackend::scripted([
        Ok(calls(&[(
            "add_track",
            json!({ "name": "Drums", "role": "drums" }),
        )])),
        Ok(calls(&[(
            "add_clip",
            json!({ "track": 0, "name": null, "bars": 1, "notes": [kick()], "launch": true }),
        )])),
        Ok(says("A kick on the one.")),
    ]);
    let turn = turn(Session::default(), &mut backend);
    assert_eq!(turn.end, TurnEnd::Done);
    assert_eq!(turn.text, "A kick on the one.");
    assert_eq!((turn.rounds, turn.refused), (3, 0));
    assert_eq!(turn.cmds.len(), 2);
    assert_eq!(
        turn.created,
        [Created::Track(TrackId(0)), Created::Clip(ClipId(1))]
    );
    // The model learned track 0's id before it used it.
    let (ok, content) = &results_seen(&backend, 1)[0];
    assert!(*ok);
    assert_eq!(
        serde_json::from_str::<Value>(content).unwrap(),
        json!({ "ok": true, "created": { "track": 0 } })
    );
    // The first round carried only the opening message.
    assert!(matches!(&backend.seen[0][..], [Item::User(text)] if text.ends_with("make a beat")));
}

#[test]
fn a_refused_call_reaches_the_model_as_a_reason_and_stages_nothing() {
    let mut base = one_track();
    let lock = Command::Lock {
        target: LockTarget::Clip(ClipId(1)),
    };
    base = apply(base, &lock, &Author::User, 0).unwrap().0;
    let mut backend = MockBackend::scripted([
        Ok(calls(&[(
            "write_notes",
            json!({ "clip": 1, "notes": [kick()] }),
        )])),
        Ok(calls(&[("set_tempo", json!({ "bpm": 96 }))])),
        Ok(says("The clip is locked, so I only slowed the tempo.")),
    ]);
    let turn = turn(base, &mut backend);
    assert_eq!(turn.end, TurnEnd::Done);
    assert_eq!(turn.cmds, [Command::SetTempo { bpm: 96.0 }]);
    assert_eq!(turn.refused, 1);
    let (ok, content) = &results_seen(&backend, 1)[0];
    assert!(!*ok);
    assert!(content.contains("locked"), "{content}");
}

#[test]
fn a_turn_that_is_cut_off_or_declined_changes_nothing() {
    for (stop, end) in [
        (Stop::MaxTokens, TurnEnd::CutOff),
        (Stop::Refusal, TurnEnd::Declined),
    ] {
        let mut backend = MockBackend::scripted([
            Ok(calls(&[("set_tempo", json!({ "bpm": 96 }))])),
            Ok(Reply {
                stop,
                ..calls(&[("play", json!({}))])
            }),
        ]);
        let turn = turn(one_track(), &mut backend);
        assert_eq!(turn.end, end);
        assert!(
            turn.cmds.is_empty() && turn.created.is_empty(),
            "half a turn was kept"
        );
    }
}

#[test]
fn a_backend_error_ends_the_turn_with_nothing() {
    let mut backend = MockBackend::scripted([
        Ok(calls(&[("set_tempo", json!({ "bpm": 96 }))])),
        Err(BackendError::BudgetExhausted),
    ]);
    let turn = turn(one_track(), &mut backend);
    assert_eq!(turn.end, TurnEnd::Failed(BackendError::BudgetExhausted));
    assert!(turn.cmds.is_empty());
}

#[test]
fn rounds_are_capped_and_what_was_staged_until_then_stands() {
    let always = |_| Ok(calls(&[("set_swing", json!({ "swing": 0.2 }))]));
    let mut backend = MockBackend::scripted((0..10).map(always));
    let limits = Limits {
        rounds: 3,
        ..Limits::PRODUCER
    };
    let turn = turn_on(one_track(), &mut backend, limits, false);
    assert_eq!(turn.end, TurnEnd::OutOfRounds);
    assert_eq!((turn.rounds, turn.cmds.len()), (3, 3));
    assert_eq!(backend.seen.len(), 3, "no fourth request was paid for");
}

#[test]
fn calls_beyond_the_cap_are_answered_but_not_run() {
    let two = calls(&[
        ("set_tempo", json!({ "bpm": 90 })),
        ("set_tempo", json!({ "bpm": 200 })),
    ]);
    let mut backend = MockBackend::scripted([Ok(two), Ok(says("unreachable"))]);
    let limits = Limits {
        calls: 1,
        ..Limits::PRODUCER
    };
    let turn = turn_on(one_track(), &mut backend, limits, false);
    assert_eq!(turn.end, TurnEnd::OutOfRounds);
    assert_eq!(turn.cmds, [Command::SetTempo { bpm: 90.0 }]);
    assert_eq!(backend.seen.len(), 1);
}

#[test]
fn a_cancelled_turn_makes_no_request() {
    let mut backend = MockBackend::scripted([Ok(says("unreachable"))]);
    let turn = turn_on(one_track(), &mut backend, Limits::PRODUCER, true);
    assert_eq!((turn.end, turn.rounds), (TurnEnd::Cancelled, 0));
    assert!(backend.seen.is_empty());
}

// ─── the tools ────────────────────────────────────────────────────────────────

fn call(name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: "c".into(),
        name: name.into(),
        args,
    }
}

fn run(stage: &mut Stage, name: &str, args: Value) -> (bool, String) {
    let plugins = plugins();
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &plugins,
        params: &|_, _| None,
        players: &["Drummer".to_string()],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let result = run_tool(stage, &world, &call(name, args));
    (result.ok, result.content)
}

#[test]
fn the_tool_list_is_every_command_but_the_users_own_plus_the_read_tools() {
    let tools = producer_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    for expected in [
        "get_project",
        "get_track",
        "list_plugins",
        "list_params",
        "write_notes",
        "set_instrument",
        "add_midi_effect",
        "play",
    ] {
        assert!(names.contains(&expected), "{expected} missing");
    }
    let user_only = [
        "lock",
        "unlock",
        "add_route",
        "set_route",
        "remove_route",
        "bind",
        "unbind",
        "record",
        "arm_track",
        "set_record_input",
        "set_audio_input",
        "record_takes",
        "audition_take",
        "record_scene",
        "record_timeline",
        "arm_automation",
        "touch_automation",
        "set_record_settings",
    ];
    for user_only in user_only {
        assert!(!names.contains(&user_only), "{user_only} offered");
    }
    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "tool names must be unique");
    // The same list in the same order every time, or the provider's cache misses.
    assert_eq!(producer_tools(), tools);
    // Every schema survives the strict-mode rewrite as a closed object.
    for tool in &tools {
        let strict = tool_schema::tool_def(&tool.name, &tool.description, tool.parameters.clone());
        assert_eq!(
            strict["parameters"]["additionalProperties"], false,
            "{}",
            tool.name
        );
    }
}

#[test]
fn an_agent_cannot_lock_or_arm_even_by_naming_the_command() {
    let mut stage = Stage::new(one_track(), producer());
    let (ok, content) = run(
        &mut stage,
        "lock",
        json!({ "target": { "kind": "track", "id": 0 } }),
    );
    assert!(!ok && content.contains("only the user"), "{content}");
    let (ok, content) = run(&mut stage, "record", json!({ "track": 0 }));
    assert!(!ok && content.contains("only the user"), "{content}");
    assert!(stage.cmds.is_empty());
}

#[test]
fn no_agent_moves_through_history_and_only_the_producer_checkpoints() {
    use crate::agent::tools::{player_tools, project_tools};
    let names = |tools: Vec<crate::llm::chat::ToolDef>| -> Vec<String> {
        tools.into_iter().map(|t| t.name).collect()
    };
    let producer_names = names([producer_tools(), project_tools().to_vec()].concat());
    let player_names = names(player_tools());
    for tool in ["checkpoint_project", "freeze_track", "bounce_in_place"] {
        assert!(producer_names.iter().any(|n| n == tool));
        assert!(!player_names.iter().any(|n| n == tool));
    }
    for moves in ["goto_step", "get_history", "undo", "redo"] {
        assert!(!producer_names.iter().any(|n| n == moves), "{moves}");
        assert!(!player_names.iter().any(|n| n == moves), "{moves}");
    }
    for mut stage in [
        Stage::new(one_track(), producer()),
        Stage::for_player(one_track(), "Drummer"),
    ] {
        let (ok, content) = run(&mut stage, "goto_step", json!({ "step": 0 }));
        assert!(!ok, "{content}");
        assert!(stage.cmds.is_empty() && stage.effects.is_empty());
    }
}

#[test]
fn an_agent_cannot_route_midi_or_bind_controllers_by_naming_the_commands() {
    let mut stage = Stage::new(one_track(), producer());
    let from = json!({ "kind": "port", "port": "MY SYNTH" });
    let to = json!({ "kind": "track", "track": 0 });
    let (ok, content) = run(&mut stage, "add_route", json!({ "from": from, "to": to }));
    assert!(!ok && content.contains("only the user"), "{content}");
    let (ok, _) = run(
        &mut stage,
        "set_route",
        json!({ "route": 1, "enabled": false }),
    );
    assert!(!ok && stage.cmds.is_empty());
    let (ok, content) = run(&mut stage, "unbind", json!({ "binding": 1 }));
    assert!(!ok && content.contains("bind controllers"), "{content}");
}

#[test]
fn a_turn_places_midi_effects_only_in_the_midi_chain() {
    let mut stage = Stage::new(one_track(), producer());
    for (name, args) in [
        ("set_instrument", json!({"track":0,"plugin":"clap:octave"})),
        (
            "add_midi_effect",
            json!({"track":0,"plugin":"lv2:urn:example:reverb","at":null}),
        ),
    ] {
        let (ok, reason) = run(&mut stage, name, args);
        assert!(!ok && reason.contains("list_plugins"), "{reason}");
    }
    let (ok, result) = run(
        &mut stage,
        "add_midi_effect",
        json!({"track":0,"plugin":"clap:octave","at":null}),
    );
    assert!(ok, "{result}");
    assert!(
        matches!(stage.cmds.as_slice(), [Command::AddMidiEffect { plugin, .. }] if plugin == "clap:octave")
    );
}

#[test]
fn only_installed_plugins_can_be_set_as_instruments() {
    let mut stage = Stage::new(one_track(), producer());
    let (ok, content) = run(
        &mut stage,
        "set_instrument",
        json!({ "track": 0, "plugin": "vst3:made-up" }),
    );
    assert!(!ok && content.contains("list_plugins"), "{content}");
    let (ok, _) = run(
        &mut stage,
        "set_instrument",
        json!({ "track": 0, "plugin": "clap:org.surge-synth-team.surge-xt" }),
    );
    assert!(ok);
    // Its parameters are not known before the turn has been applied.
    let (ok, content) = run(
        &mut stage,
        "list_params",
        json!({ "track": 0, "query": null }),
    );
    assert!(!ok && content.contains("not running"), "{content}");
    let (ok, content) = run(
        &mut stage,
        "set_param",
        json!({ "track": 0, "plugin": "clap:org.surge-synth-team.surge-xt", "id": 1, "value": 0.5 }),
    );
    assert!(!ok && content.contains("next turn"), "{content}");
    assert_eq!(stage.cmds.len(), 1);
    assert_eq!(stage.refused, 3);
}

#[test]
fn read_tools_show_the_staged_project_and_filter_lists() {
    let mut stage = Stage::new(one_track(), producer());
    run(&mut stage, "set_tempo", json!({ "bpm": 133 }));
    let (ok, project) = run(&mut stage, "get_project", json!({}));
    assert!(
        ok && project.contains("133 BPM") && project.contains("Bass"),
        "{project}"
    );
    let (ok, track) = run(&mut stage, "get_track", json!({ "track": 0 }));
    assert!(ok && track.contains("gain"), "{track}");
    assert!(!run(&mut stage, "get_track", json!({ "track": 7 })).0);
    let (_, all) = run(&mut stage, "list_plugins", json!({ "query": null }));
    assert_eq!(all.lines().count(), 3);
    let (_, midi) = run(
        &mut stage,
        "list_plugins",
        json!({ "query": "MIDI effect" }),
    );
    assert!(
        midi.starts_with("clap:octave") && midi.lines().count() == 1,
        "{midi}"
    );
    let (_, synths) = run(
        &mut stage,
        "list_plugins",
        json!({ "query": "SURGE instrument" }),
    );
    assert!(
        synths.starts_with("clap:org.surge-synth-team.surge-xt") && synths.lines().count() == 1
    );
    let (ok, none) = run(&mut stage, "list_plugins", json!({ "query": "piano" }));
    assert!(ok && none.contains("No plugins match"));
    assert_eq!(stage.cmds.len(), 1, "reads stage nothing");
}

#[test]
fn nothing_a_model_sends_can_break_a_tool() {
    let mut stage = Stage::new(one_track(), producer());
    for (name, args) in [
        ("set_tempo", Value::Null),
        ("set_tempo", json!("fast")),
        ("set_tempo", json!({ "bpm": "fast" })),
        ("set_tempo", json!({ "bpm": 100, "extra": 1 })),
        ("no_such_tool", json!({})),
        ("get_track", json!({ "track": -1 })),
        ("write_notes", json!({ "clip": 99, "notes": [] })),
    ] {
        let (ok, content) = run(&mut stage, name, args.clone());
        assert!(!ok, "{name} {args} was accepted");
        assert!(serde_json::from_str::<Value>(&content).unwrap()["reason"].is_string());
    }
    assert!(stage.cmds.is_empty());
    assert_eq!(stage.refused, 7);
}

#[test]
fn a_turn_keeps_its_work_before_the_bar_line_and_drops_it_once_the_line_has_passed() {
    use std::cell::Cell;
    use std::time::Duration;
    let plugins = plugins();
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &plugins,
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    // `left` is asked before each round and when each reply arrives; the
    // fourth time is when the second reply has come back.
    let run = |backend: &mut MockBackend, times: [Duration; 4]| {
        let asked = Cell::new(0);
        let left = || {
            let t = times[asked.get().min(3)];
            asked.set(asked.get() + 1);
            Some(t)
        };
        run_turn(
            backend,
            context::PRODUCER,
            &producer_tools(),
            &world,
            Stage::new(Session::default(), producer()),
            "The user asks:\nmake a beat".into(),
            Limits::PRODUCER,
            &AtomicBool::new(false),
            &left,
            &Default::default(),
        )
    };
    let script = || {
        MockBackend::scripted([
            Ok(calls(&[(
                "add_track",
                json!({ "name": "Drums", "role": "drums" }),
            )])),
            Ok(calls(&[(
                "add_clip",
                json!({ "track": 0, "name": null, "bars": 1, "notes": [kick()], "launch": true }),
            )])),
            Ok(says("A kick on the one.")),
        ])
    };
    let minute = Duration::from_secs(60);
    // The second reply comes just before the line: the first round's track lands, not its clip.
    let mut backend = script();
    let turn = run(
        &mut backend,
        [minute, minute, minute, Duration::from_millis(100)],
    );
    assert_eq!(turn.end, TurnEnd::Late);
    assert_eq!((turn.rounds, backend.seen.len()), (2, 2));
    assert_eq!(turn.created, [Created::Track(TrackId(0))]);
    // It comes after the line: what the turn staged would land in the next section.
    let mut backend = script();
    let turn = run(&mut backend, [minute, minute, minute, Duration::ZERO]);
    assert_eq!(turn.end, TurnEnd::Missed);
    assert!(turn.cmds.is_empty() && turn.created.is_empty());
    // Too little time for a round: no model call at all.
    let mut backend = script();
    let turn = run(&mut backend, [Duration::from_secs(3); 4]);
    assert_eq!(
        (turn.end, turn.rounds, backend.seen.len()),
        (TurnEnd::Late, 0, 0)
    );
}

#[test]
fn the_time_left_runs_out_at_the_bar_line_and_only_while_playing() {
    use crate::agent::turn::until_bar;
    use crate::conductor::Anchor;
    use std::time::{Duration, Instant};
    let at = Instant::now();
    // 120 BPM: 1920 ticks a second, so the line of bar 1 (3840 ticks) is 2 s in.
    let playing = Anchor {
        at,
        tick: 0.0,
        rate: 1920.0,
        end: None,
    };
    let after = |ms| at + Duration::from_millis(ms);
    let ms = |left: Option<Duration>| left.map(|d| d.as_millis());
    let steady = |from: f64, to: f64| (to - from).max(0.0) / 1920.0;
    assert_eq!(
        ms(until_bar(Some(playing), after(1700), 3840, steady)),
        Some(300)
    );
    assert_eq!(
        ms(until_bar(Some(playing), after(2500), 3840, steady)),
        Some(0)
    );
    assert_eq!(
        ms(until_bar(Some(playing), after(1700), 7680, steady)),
        Some(2300)
    );
    let stopped = Anchor {
        rate: 0.0,
        ..playing
    };
    assert_eq!(until_bar(Some(stopped), after(500), 3840, steady), None);
    assert_eq!(until_bar(None, after(500), 3840, steady), None);
}

#[test]
fn the_time_left_to_a_bar_line_follows_a_ramp() {
    use crate::agent::turn::until_bar;
    use crate::conductor::Anchor;
    use std::time::Instant;
    // 90 to 180 BPM over 8 bars from the song's start: the line of bar 4
    // comes after 8.65 s, not the 10.7 s it would take at 90 BPM.
    let mut session = Session::default();
    for cmd in [
        json!({"cmd":"set_tempo","bpm":90.0}),
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"name":"A"}),
        json!({"cmd":"place_clip","clip":1,"start":0,"len":3840}),
        json!({"cmd":"set_tempo_change","tick":8 * 3840,"bpm":180.0,"ramp":true}),
        json!({"cmd":"play"}),
    ] {
        let cmd = serde_json::from_value(cmd).unwrap();
        session = apply(session, &cmd, &Author::User, 0).unwrap().0;
    }
    let (handle, _ports, _thread) = crate::conductor::spawn(session, Box::new(|_| true));
    let at = Instant::now();
    let heard = Anchor {
        at,
        tick: 0.0,
        rate: 1440.0,
        end: None,
    };
    let view = handle.view();
    let left = until_bar(Some(heard), at, 4 * 3840, |from, to| {
        view.seconds_between(from, to)
    });
    let expected = 60.0 / 960.0 * 30_720.0 / 90.0 * 1.5f64.ln();
    assert!(
        (left.unwrap().as_secs_f64() - expected).abs() < 1e-6,
        "{left:?}"
    );
    assert!((expected - 8.65).abs() < 0.01);
}
