// ─── tests/agent_tests.rs ─────────────────────────────────────────────────────
// A whole Producer turn (src/agent/turns.rs) against a real conductor, with a
// scripted or keyword-driven stand-in for the model.  No network.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::json;

use crate::agent::{Line, Memory, Outside, Who, label, prompt_turn};
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor::{Handle, spawn};
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Item, Reply, Request};
use crate::llm::mock::{MockBackend, calls, says};
use crate::model::{ClipId, LockTarget};

const WAIT: Duration = Duration::from_secs(2);

fn conductor() -> Handle {
    spawn(Session::default(), Box::new(|_| true)).0
}

fn ask(
    backend: &mut dyn ChatBackend,
    handle: &Handle,
    memory: &mut Memory,
    prompt: &str,
) -> Vec<Line> {
    prompt_turn(
        backend,
        handle,
        &[],
        &Outside::new(None, "/nonexistent".into()),
        memory,
        prompt,
        &Default::default(),
    )
    .lines
}

fn user(handle: &Handle, label: &str, cmd: Command) {
    let tx = Transaction {
        author: Author::User,
        label: label.into(),
        at: At::Now,
        cmds: vec![cmd],
    };
    handle.submit(tx).recv_timeout(WAIT).unwrap().unwrap();
}

fn notes(text: &[Line]) -> Vec<&str> {
    text.iter()
        .filter(|l| l.who == Who::Note)
        .map(|l| l.text.as_str())
        .collect()
}

fn beat() -> [Result<Reply, BackendError>; 3] {
    let kick = json!({ "start": 0, "len": 240, "pitch": 36 });
    [
        Ok(calls(&[(
            "add_track",
            json!({ "name": "Drums", "role": "drums" }),
        )])),
        Ok(calls(&[(
            "add_clip",
            json!({ "track": 0, "bars": 1, "notes": [kick], "launch": true }),
        )])),
        Ok(says("A kick on the one, playing.")),
    ]
}

#[test]
fn a_turn_lands_as_one_undo_step_labelled_with_the_producer_and_the_request() {
    let handle = conductor();
    let mut backend = MockBackend::scripted(beat());
    let lines = ask(
        &mut backend,
        &handle,
        &mut Memory::default(),
        "make  a\nbeat",
    );
    assert_eq!(
        lines[0],
        Line {
            who: Who::Producer,
            text: "A kick on the one, playing.".into()
        }
    );
    assert_eq!(notes(&lines), ["Applied as one step (2 changes)."]);

    let view = handle.view();
    assert_eq!(view.session.project.tracks.len(), 1);
    assert_eq!(view.session.project.rev, 1, "two commands, one revision");
    let entry = view.log.last().unwrap();
    assert_eq!(entry.author, Author::Agent("Producer".into()));
    assert_eq!(entry.label, "Producer: make a beat");
    assert_eq!(view.undo.as_deref(), Some("Producer: make a beat"));

    // One undo takes the whole turn back.
    assert_eq!(
        handle.undo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("Producer: make a beat")
    );
    assert!(handle.view().session.project.tracks.is_empty());
}

#[test]
fn the_label_is_one_short_line() {
    assert_eq!(label("slower"), "Producer: slower");
    let long = label(&"very ".repeat(40));
    assert!(
        long.ends_with("...") && long.chars().count() <= "Producer: ".len() + 63,
        "{long}"
    );
}

/// A model whose last answer arrives only after something else happened.
struct Meanwhile<F: FnMut()> {
    inner: MockBackend,
    happens: F,
}

impl<F: FnMut()> ChatBackend for Meanwhile<F> {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        if self.inner.script.len() == 1 {
            (self.happens)();
        }
        self.inner.round(request)
    }
}

#[test]
fn a_sound_can_only_come_from_an_instrument_the_turn_saw_or_installed() {
    use crate::agent::tools::{Effect, PluginInfo};
    use crate::model::TrackId;

    let plugin = PluginInfo {
        key: "clap:sine".into(),
        name: "Sine".into(),
        vendor: String::new(),
        instrument: true,
        midi_effect: false,
    };
    for (already_there, overtaken) in [(true, false), (false, false), (false, true)] {
        let handle = conductor();
        user(
            &handle,
            "Track",
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
        );
        let install = || {
            user(
                &handle,
                "Install",
                Command::SetInstrument {
                    track: TrackId(0),
                    plugin: Some(plugin.key.clone()),
                },
            )
        };
        if already_there {
            install();
        }
        let mut model = Meanwhile {
            inner: MockBackend::scripted([
                Ok(calls(&[
                    ("set_instrument", json!({"track":0,"plugin":plugin.key})),
                    (
                        "save_sound",
                        json!({"track":0,"name":"Pulse","role":"lead","tags":[]}),
                    ),
                    ("set_tempo", json!({"bpm":97})),
                ])),
                Ok(says("Done.")),
            ]),
            happens: || {
                if overtaken {
                    install();
                }
            },
        };
        let outcome = prompt_turn(
            &mut model,
            &handle,
            std::slice::from_ref(&plugin),
            &Outside::new(None, "/nonexistent".into()),
            &mut Memory::default(),
            "Keep the lead sound",
            &Default::default(),
        );
        let view = handle.view();
        assert_eq!(view.session.project.tempo.bpm, 97.0);
        let [Effect::SaveSound { instance, .. }] = outcome.effects.as_slice() else {
            panic!("missing sound request: {:?}", outcome.lines);
        };
        let live = view
            .session
            .project
            .instrument(TrackId(0))
            .unwrap()
            .instance();
        assert_eq!(instance.as_ref(), (!overtaken).then_some(&live));
    }
}

#[test]
fn a_turn_the_conductor_refuses_is_reported_and_changes_nothing() {
    let handle = conductor();
    ask(
        &mut MockBackend::scripted(beat()),
        &handle,
        &mut Memory::default(),
        "make a beat",
    );
    let rev = handle.view().session.project.rev;
    let script = [
        Ok(calls(&[
            ("set_tempo", json!({ "bpm": 90 })),
            ("write_notes", json!({ "clip": 1, "notes": [] })),
        ])),
        Ok(says("Slower, and the clip is empty now.")),
    ];
    // The user locks the clip the turn wrote into.
    let lock = Command::Lock {
        target: LockTarget::Clip(ClipId(1)),
    };
    let mut backend = Meanwhile {
        inner: MockBackend::scripted(script),
        happens: || user(&handle, "lock", lock.clone()),
    };
    let lines = ask(
        &mut backend,
        &handle,
        &mut Memory::default(),
        "slower and clear the clip",
    );
    let note = notes(&lines).join(" ");
    assert!(
        note.starts_with("Not applied:") && note.contains("locked"),
        "{note}"
    );
    let view = handle.view();
    assert_eq!(
        view.session.project.tempo.bpm, 120.0,
        "the tempo change went with the rest"
    );
    assert_eq!(
        view.session.project.rev,
        rev + 1,
        "only the user's lock happened"
    );
}

#[test]
fn a_turn_overtaken_by_another_project_lands_nowhere() {
    let handle = conductor();
    ask(
        &mut MockBackend::scripted(beat()),
        &handle,
        &mut Memory::default(),
        "make a beat",
    );
    // The other project has the same ids (they start at 0 in each one), so
    // the turn's commands would apply to it.
    let other = handle.view().session.clone();
    let open = || {
        let opened = handle.open(other.clone(), Vec::new(), Author::User, "Open");
        opened.recv_timeout(WAIT).unwrap();
    };
    let overtaken = |script: Vec<Result<Reply, BackendError>>| {
        let mut backend = Meanwhile {
            inner: MockBackend::scripted(script),
            happens: open,
        };
        let outcome = prompt_turn(
            &mut backend,
            &handle,
            &[],
            &Outside::new(None, "/nonexistent".into()),
            &mut Memory::default(),
            "slower",
            &Default::default(),
        );
        let note = notes(&outcome.lines).join(" ");
        assert!(note.contains("another project was opened"), "{note}");
        assert!(!outcome.applied && outcome.effects.is_empty());
        let view = handle.view();
        assert_eq!(view.session.project.tempo.bpm, 120.0);
        assert_eq!(
            view.session.project.rev,
            view.epoch(),
            "only the open happened"
        );
    };
    // A turn with changes, and one that only talks.
    overtaken(vec![
        Ok(calls(&[("set_tempo", json!({ "bpm": 90 }))])),
        Ok(says("Slower.")),
    ]);
    overtaken(vec![Ok(says("Nothing to change."))]);
}

#[test]
fn a_failed_turn_says_why_and_applies_nothing() {
    let handle = conductor();
    let mut backend = MockBackend::scripted([
        Ok(calls(&[("set_tempo", json!({ "bpm": 90 }))])),
        Err(BackendError::BudgetExhausted),
    ]);
    let lines = ask(&mut backend, &handle, &mut Memory::default(), "slower");
    let note = notes(&lines).join(" ");
    assert!(
        note.contains("spending limit") && note.contains("Nothing was changed"),
        "{note}"
    );
    assert_eq!(handle.view().session.project.rev, 0);
}

#[test]
fn a_stop_while_the_last_reply_is_on_its_way_lands_nothing() {
    let handle = conductor();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    // Stop in the second round, after staging the tempo but before returning the reply.
    let mut backend = Meanwhile {
        inner: MockBackend::scripted([
            Ok(calls(&[("set_tempo", json!({ "bpm": 97 }))])),
            Ok(says("97 it is.")),
        ]),
        happens: || cancel.store(true, std::sync::atomic::Ordering::Release),
    };
    let outcome = prompt_turn(
        &mut backend,
        &handle,
        &[],
        &Outside::new(None, "/nonexistent".into()),
        &mut Memory::default(),
        "a little faster, please",
        &cancel,
    );
    assert!(!outcome.applied);
    assert_eq!(
        outcome.lines.last().map(|l| l.text.as_str()),
        Some("Cancelled; nothing was changed.")
    );
    let view = handle.view();
    assert_eq!(view.session.project.tempo.bpm, 120.0);
    assert_eq!(view.undo, None, "no undo step");
}

#[test]
fn the_next_turn_is_told_what_the_user_changed_and_what_was_said() {
    let handle = conductor();
    let mut memory = Memory::default();
    ask(
        &mut MockBackend::scripted(beat()),
        &handle,
        &mut memory,
        "make a beat",
    );
    user(&handle, "tempo by hand", Command::SetTempo { bpm: 140.0 });

    let mut backend = MockBackend::scripted([Ok(says("Nothing to add."))]);
    ask(&mut backend, &handle, &mut memory, "anything else?");
    let Some(Item::User(opening)) = backend.seen[0].first() else {
        panic!("no opening")
    };
    assert!(
        opening.contains("140 BPM"),
        "the project as it is now:\n{opening}"
    );
    assert!(
        opening.contains("Changed by others") && opening.contains("tempo by hand"),
        "{opening}"
    );
    assert!(
        !opening.contains("rev 1 by"),
        "its own turn is not news to it:\n{opening}"
    );
    assert!(
        opening.contains("User: make a beat") && opening.contains("A kick on the one"),
        "{opening}"
    );
    assert!(
        opening.ends_with("The user asks:\nanything else?"),
        "{opening}"
    );
}

#[test]
fn without_a_model_the_mock_understands_tempo_play_and_stop() {
    let handle = conductor();
    let mut memory = Memory::default();
    let lines = ask(
        &mut MockBackend::default(),
        &handle,
        &mut memory,
        "Tempo 96 and play",
    );
    assert_eq!(notes(&lines), ["Applied as one step (2 changes)."]);
    let view = handle.view();
    assert_eq!(view.session.project.tempo.bpm, 96.0);
    assert!(view.session.perf.playing);

    let lines = ask(
        &mut MockBackend::default(),
        &handle,
        &mut memory,
        "write me a symphony",
    );
    assert!(
        lines[0].text.contains("No model is in use"),
        "{:?}",
        lines[0]
    );
    assert!(notes(&lines).is_empty(), "nothing to apply");
}

#[test]
fn the_panel_shows_what_was_spent_against_the_limit_if_there_is_one() {
    use crate::ui::producer::spend_line;
    assert_eq!(spend_line(0.0123, 2.0), "$0.012 of $2.00");
    assert_eq!(spend_line(0.5, 0.0), "$0.500");
}

/// One real Producer turn on the configured model.  Billed: a few cents at
/// most (the assertion at the end holds it under 5).  Needs OPENAI_API_KEY.
#[test]
#[ignore = "bills one real Producer turn (OPENAI_API_KEY from env or .env)"]
fn live_producer_turn_builds_a_beat() {
    use crate::config;
    use crate::llm::backend::{HttpBackend, session_spent_usd};

    let cfg = config::get();
    let id = config::role_model(cfg, &cfg.roles.producer, &config::selectable_models());
    let mut backend = HttpBackend::for_model(&id, cfg).expect("a usable Producer model");
    let handle = conductor();
    let before = session_spent_usd();
    let lines = ask(
        &mut backend,
        &handle,
        &mut Memory::default(),
        "Add a drum track with a one-bar four-on-the-floor kick clip and start it playing.",
    );
    let spent = session_spent_usd() - before;
    for line in &lines {
        println!("{:?}: {}", line.who, line.text);
    }
    println!(
        "model {id}: {} input + {} output tokens, ${spent:.4}",
        backend.usage.input, backend.usage.output
    );
    assert!(
        notes(&lines).iter().any(|n| n.starts_with("Applied")),
        "{lines:?}"
    );
    let view = handle.view();
    let project = &view.session.project;
    let kicks = project
        .tracks
        .iter()
        .flat_map(|t| t.clips.iter())
        .map(|c| c.notes.len())
        .max()
        .unwrap_or(0);
    assert!(kicks >= 4, "expected four kicks, found {kicks}");
    assert!(view.session.perf.playing, "it was asked to start it");
    assert!(spent < 0.05, "one turn cost ${spent:.4}");
}

#[test]
fn an_asked_turn_answers_with_its_own_lines_whatever_is_asked_next() {
    let agents = crate::agent::spawn_with(
        conductor(),
        crate::engine::registry::Registry::default(),
        crate::agent::scripted_models(vec![says("First.").into(), says("Second.").into()], vec![]),
        Outside::new(None, "/nonexistent".into()).without_provider(),
    );
    let answer = agents.ask("one");
    agents.prompt("two");
    let deadline = std::time::Instant::now() + WAIT;
    while !agents.status(|s| s.lines.iter().any(|l| l.text == "Second.")) {
        assert!(std::time::Instant::now() < deadline, "the second turn");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (landed, lines) = answer.answer.recv_timeout(WAIT).unwrap();
    assert!(landed);
    let said: Vec<_> = lines
        .iter()
        .filter(|l| l.who == Who::Producer)
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(said, ["First."]);
    assert!(answer.answer.try_recv().is_err(), "one answer per request");
}

fn scripted_producer(
    handle: &Handle,
    replies: Vec<crate::llm::mock::Scripted>,
) -> crate::agent::Handle {
    crate::agent::spawn_with(
        handle.clone(),
        crate::engine::registry::Registry::default(),
        crate::agent::scripted_models(replies, vec![]),
        Outside::new(None, "/nonexistent".into()).without_provider(),
    )
}

/// Each request waits for the test to supply its answer. The first turn
/// stays in flight until the test has cancelled or replaced its owner.
pub(super) fn producer_rounds(
    handle: &Handle,
    outside: Outside,
) -> (
    crate::agent::Handle,
    impl Fn() -> crossbeam_channel::Sender<Reply>,
) {
    use crossbeam_channel::{Sender, bounded, unbounded};

    struct Producer(Sender<Sender<Reply>>);
    impl ChatBackend for Producer {
        fn round(&mut self, _: &Request<'_>) -> Result<Reply, BackendError> {
            let (send, receive) = bounded(1);
            self.0.send(send).unwrap();
            Ok(receive
                .recv_timeout(Duration::from_secs(10))
                .expect("reply from the test"))
        }
    }

    let (send, rounds) = unbounded();
    let models: crate::agent::Models = std::sync::Arc::new(move |_, _| crate::agent::Model {
        backend: Box::new(Producer(send.clone())),
        name: "scripted".into(),
        note: None,
        mock: false,
    });
    let agents = crate::agent::spawn_with(handle.clone(), Default::default(), models, outside);
    (agents, move || {
        rounds.recv_timeout(WAIT).expect("a Producer round")
    })
}

#[test]
fn stopping_a_producer_edit_waiting_for_its_bar_prevents_the_commit() {
    let handle = conductor();
    user(&handle, "Play", Command::Play);
    let clock = &handle.shared().clock;
    clock.set(true, 1_000.0);
    let before = handle.view();
    let agents = scripted_producer(
        &handle,
        vec![
            calls(&[("set_tempo", json!({ "bpm": 97 }))]).into(),
            says("Changed.").into(),
        ],
    );
    let asked = agents.ask("set the tempo to 97");
    let deadline = std::time::Instant::now() + WAIT;
    while !handle
        .view()
        .upcoming
        .as_ref()
        .is_some_and(|p| p.landing_bar == 3_840 && p.project.tempo.bpm == 97.0)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the Producer's queued tempo"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
    asked.cancel.cancel();
    clock.set(true, 3_648.0);
    let (landed, lines) = asked.answer.recv_timeout(WAIT).unwrap();
    let after = handle.view();
    assert_eq!(
        (landed, after.session.project.tempo.bpm, &after.undo),
        (false, before.session.project.tempo.bpm, &before.undo),
        "{lines:?}"
    );
}

#[test]
fn stopping_one_bar_edit_updates_the_queue_before_the_refusal() {
    use crate::command::Refusal;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let handle = conductor();
    user(&handle, "Play", Command::Play);
    handle.shared().clock.set(true, 1_000.0);
    let epoch = handle.view().epoch();
    let tempo = |bpm| Transaction {
        author: Author::User,
        label: "Tempo".into(),
        at: At::NextBar,
        cmds: vec![Command::SetTempo { bpm }],
    };
    let stop = Arc::new(AtomicBool::new(false));
    let answer = handle.submit_stoppable(tempo(97.0), vec![], epoch, Arc::clone(&stop));

    // The remaining edit is checked as the conductor rebuilds the preview.
    // Observe the reply there, before the new view can reach the caller.
    let pending = answer.clone();
    let (observed, previews) = crossbeam_channel::unbounded();
    let _other = handle.submit_checked(epoch, tempo(110.0), "tempo changed", move |project| {
        let _ = observed.send((project.tempo.bpm, pending.is_empty()));
        true
    });
    let deadline = std::time::Instant::now() + WAIT;
    let reply_pending_at = |tempo| loop {
        let (bpm, pending) = previews.recv_deadline(deadline).unwrap();
        if bpm == tempo {
            return pending;
        }
    };
    // First both edits are queued, then the second sees the original tempo again.
    assert!(reply_pending_at(97.0));
    stop.store(true, Ordering::Release);
    assert!(reply_pending_at(120.0), "refusal preceded publication");
    assert!(matches!(answer.recv_timeout(WAIT).unwrap(),
        Err(Refusal::Invalid(reason)) if reason == crate::conductor::STOPPED));
    let view = handle.view();
    assert_eq!(view.session.project.tempo.bpm, 120.0);
    let next = view.upcoming.as_ref().unwrap();
    assert_eq!(next.authors.len(), 1);
    assert_eq!(next.project.tempo.bpm, 110.0);
}

#[test]
fn stopping_a_producer_edit_waiting_for_its_bar_takes_it_out_of_what_comes_next() {
    let handle = conductor();
    user(&handle, "Play", Command::Play);
    handle.shared().clock.set(true, 1_000.0);
    let agents = scripted_producer(
        &handle,
        vec![
            calls(&[("set_tempo", json!({ "bpm": 97 }))]).into(),
            says("Changed.").into(),
        ],
    );
    let asked = agents.ask("set the tempo to 97");
    let deadline = std::time::Instant::now() + WAIT;
    while handle.view().upcoming.is_none() {
        assert!(std::time::Instant::now() < deadline, "the queued tempo");
        std::thread::sleep(Duration::from_millis(1));
    }
    asked.cancel.cancel();
    // The bar line is never reached: the stop alone ends the turn.
    let (landed, lines) = asked.answer.recv_timeout(WAIT).unwrap();
    assert!(!landed, "{lines:?}");
    assert_eq!(notes(&lines), ["Cancelled; nothing was changed."]);
    assert!(
        handle.view().upcoming.is_none(),
        "the stopped edit still comes"
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
}

#[test]
fn stopping_a_waiting_request_leaves_the_running_one_alone() {
    let handle = conductor();
    let (agents, next_round) = producer_rounds(
        &handle,
        Outside::new(None, "/nonexistent".into()).without_provider(),
    );
    let a = agents.ask("faster");
    let first = next_round();
    let b = agents.ask("even faster");
    b.cancel.cancel();
    first
        .send(calls(&[("set_tempo", json!({ "bpm": 97 }))]))
        .unwrap();
    next_round().send(says("A.")).unwrap();
    let (landed, _) = a.answer.recv_timeout(WAIT).unwrap();
    assert!(landed, "A was stopped by B's Stop");
    let (landed, lines) = b.answer.recv_timeout(WAIT).unwrap();
    assert!(!landed);
    assert_eq!(notes(&lines), ["Cancelled; nothing was changed."]);
    assert_eq!(handle.view().session.project.tempo.bpm, 97.0);
    assert!(
        agents.status(|s| s.lines.iter().all(|l| l.text != "even faster")),
        "B ran"
    );
}

#[test]
fn stopping_the_running_request_leaves_the_next_one_alone() {
    let handle = conductor();
    let (agents, next_round) = producer_rounds(
        &handle,
        Outside::new(None, "/nonexistent".into()).without_provider(),
    );
    let a = agents.ask("faster");
    let first = next_round();
    let b = agents.ask("even faster");
    a.cancel.cancel();
    first
        .send(calls(&[("set_tempo", json!({ "bpm": 97 }))]))
        .unwrap();
    let (landed, lines) = a.answer.recv_timeout(WAIT).unwrap();
    assert!(!landed);
    assert_eq!(notes(&lines), ["Cancelled; nothing was changed."]);
    next_round()
        .send(calls(&[("set_tempo", json!({ "bpm": 99 }))]))
        .unwrap();
    next_round().send(says("B.")).unwrap();
    let (landed, _) = b.answer.recv_timeout(WAIT).unwrap();
    assert!(landed, "B was stopped by A's Stop");
    assert_eq!(handle.view().session.project.tempo.bpm, 99.0);
}
