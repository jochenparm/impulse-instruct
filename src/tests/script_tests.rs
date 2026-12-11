// ─── tests/script_tests.rs ────────────────────────────────────────────────────
// The stand-in script (`--mock-script`): the file, the turns that answer from
// it, its ear and its voice.  No network.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::agent::voice::{SILENT, hear_scripted, tone};
use crate::agent::{self, Line, Memory, Outside, Role, Who, profile, prompt_turn};
use crate::audio::capture::Recording;
use crate::command::{At, Author, Session, Transaction};
use crate::conductor::spawn;
use crate::engine::registry::Registry;
use crate::llm::chat::{ChatBackend, Item, Request, Stop, ToolResult};
use crate::llm::mock::{Script, ScriptBackend};

#[test]
fn a_script_gives_each_role_its_replies_and_what_was_heard() {
    let script = Script::parse(
        r#"{
            "producer": [
                { "text": "Faster.", "calls": [["set_tempo", { "bpm": 97 }], ["play", {}]] },
                { "text": "Done." }
            ],
            "heard": ["set the tempo to 97"]
        }"#,
    )
    .unwrap();
    let replies: Vec<_> = script.producer.iter().map(|s| &s.reply).collect();
    let [faster, done] = &replies[..] else {
        panic!("{:?}", script.producer)
    };
    assert_eq!(
        (faster.stop, faster.text.as_str()),
        (Stop::ToolUse, "Faster.")
    );
    let named: Vec<_> = faster.calls.iter().map(|c| (&*c.name, &c.args)).collect();
    assert_eq!(
        named,
        [("set_tempo", &json!({ "bpm": 97 })), ("play", &json!({}))]
    );
    assert_ne!(faster.calls[0].id, faster.calls[1].id);
    assert_eq!((done.stop, done.text.as_str()), (Stop::End, "Done."));
    assert!(script.player.is_empty());
    assert_eq!(script.heard, ["set the tempo to 97"]);

    assert!(Script::parse("{}").unwrap().producer.is_empty());
    for broken in [
        r#"{ "producr": [] }"#,
        r#"{ "producer": [{ "calls": ["play"] }] }"#,
        "[",
    ] {
        let why = Script::parse(broken).unwrap_err();
        assert!(why.starts_with("not a stand-in script"), "{why}");
    }
}

fn request_after(items: &[Item]) -> Request<'_> {
    Request {
        system: "",
        tools: &[],
        items,
        max_output_tokens: 100,
    }
}

#[test]
fn turns_share_the_list_and_a_used_up_one_ends_a_turn_with_the_refusals() {
    let script =
        Script::parse(r#"{ "producer": [{ "text": "one" }, { "text": "two" }] }"#).unwrap();
    let shared = std::sync::Arc::new(std::sync::Mutex::new(VecDeque::from(script.producer)));
    let opening = [Item::User("make a beat".into())];
    let mut first = ScriptBackend(shared.clone());
    let mut second = ScriptBackend(shared);
    let text = |b: &mut ScriptBackend, items| b.round(&request_after(items)).unwrap().text;
    assert_eq!(text(&mut first, &opening), "one");
    assert_eq!(text(&mut second, &opening), "two");
    // Used up: no call is made of a request ...
    let left = second.round(&request_after(&opening)).unwrap();
    assert!(left.calls.is_empty() && left.text.contains("no reply left"));
    // ... and what became of the last calls is said.
    let refused = ToolResult {
        call_id: "call_0".into(),
        ok: false,
        content: "locked".into(),
    };
    let results = [Item::User("x".into()), Item::Results(vec![refused])];
    assert!(text(&mut first, &results).contains("1 of my changes were refused"));
}

#[test]
fn a_delayed_reply_comes_once_its_time_has_passed() {
    let script = Script::parse(
        r#"{ "producer": [{ "text": "slow", "delay_ms": 150 }, { "text": "quick" }] }"#,
    )
    .unwrap();
    let delays: Vec<_> = script.producer.iter().map(|s| s.delay).collect();
    assert_eq!(delays, [Duration::from_millis(150), Duration::ZERO]);
    let shared = std::sync::Arc::new(std::sync::Mutex::new(VecDeque::from(script.producer)));
    let mut model = ScriptBackend(shared);
    let opening = [Item::User("make a beat".into())];
    let asked = Instant::now();
    assert_eq!(model.round(&request_after(&opening)).unwrap().text, "slow");
    let took = asked.elapsed();
    assert!(took >= Duration::from_millis(150), "{took:?}");
    assert_eq!(model.round(&request_after(&opening)).unwrap().text, "quick");
    // A delay is a whole number of milliseconds.
    for broken in [
        r#"{ "player": [{ "delay_ms": -1 }] }"#,
        r#"{ "player": [{ "delay_ms": "1s" }] }"#,
    ] {
        assert!(Script::parse(broken).is_err(), "{broken}");
    }
}

fn clip(samples: Vec<f32>) -> Recording {
    Recording {
        sample_rate: 48_000,
        samples,
    }
}

#[test]
fn a_silent_clip_is_refused_and_one_with_sound_is_the_next_line() {
    let mut heard = VecDeque::from(["play".to_string(), "stop".to_string()]);
    let silence = clip(vec![SILENT / 2.0; 24_000]);
    assert_eq!(
        hear_scripted(&silence, &mut heard),
        Err("the clip is silent".into())
    );
    assert_eq!(heard.len(), 2, "a silent clip takes no line");
    let mut sound = vec![0.0; 24_000];
    sound[100] = -0.2;
    assert_eq!(
        hear_scripted(&clip(sound.clone()), &mut heard),
        Ok("play".into())
    );
    assert_eq!(
        hear_scripted(&clip(sound.clone()), &mut heard),
        Ok("stop".into())
    );
    assert!(hear_scripted(&clip(sound), &mut heard).is_err());
}

#[test]
fn the_stand_in_says_anything_as_half_a_second_of_880_hz() {
    let speech = tone("Set to 97.", "marin").unwrap();
    assert_eq!(speech.samples.len() as u32, speech.rate / 2);
    let (hz, _) =
        crate::audio::analysis::detect_pitch_hz(&speech.samples, speech.rate as f32).unwrap();
    assert!((hz - 880.0).abs() < 4.0, "{hz}");
}

#[test]
fn a_scripted_turn_runs_its_calls_and_the_profile_writer_gets_the_mock() {
    let script = Script::parse(
        r#"{ "producer": [
            { "calls": [["add_track", { "name": "Drums", "role": "drums" }]] },
            { "text": "A drum track." }
        ] }"#,
    )
    .unwrap();
    let models = agent::scripted_models(script.producer, script.player);
    assert!(
        models(Role::Producer, profile::WRITER).mock,
        "no profile is scripted"
    );
    let mut model = models(Role::Producer, agent::PRODUCER);
    assert!(!model.mock && model.name == "script");
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let lines = prompt_turn(
        model.backend.as_mut(),
        &conductor,
        &[],
        &Outside::new(None, "/nonexistent".into()),
        &mut Memory::default(),
        "drums please",
        &AtomicBool::new(false),
    )
    .lines;
    assert_eq!(
        lines[0],
        Line {
            who: Who::Producer,
            text: "A drum track.".into()
        }
    );
    assert_eq!(conductor.view().session.project.tracks[0].name, "Drums");
}

#[test]
fn the_jam_starts_on_a_script() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let setup = Transaction {
        author: Author::User,
        label: "keys".into(),
        at: At::Now,
        cmds: vec![crate::command::Command::AddTrack {
            name: "Keys".into(),
            role: None,
        }],
    };
    conductor
        .submit(setup)
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let agents = agent::spawn_with(
        conductor,
        Registry::default(),
        agent::scripted_models(Vec::new(), Vec::new()),
        Outside::new(None, "/nonexistent".into()),
    );
    agents.jam(true);
    let started = Instant::now();
    while !agents.status(|s| s.jam) {
        assert!(started.elapsed() < Duration::from_secs(2), "no jam");
        std::thread::sleep(Duration::from_millis(10));
    }
}
