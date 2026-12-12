// ─── tests/voice_tests.rs ─────────────────────────────────────────────────────
// The Producer's voice and its ear: the transcription request, what speech
// costs, the say tool, and a spoken line and a spoken prompt through the
// band leader with a stand-in for the provider and the engine.  No network.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::tools::{
    Effect, PluginInfo, Stage, World, player_tools, producer_tools, run_tool, say_tool,
};
use crate::agent::voice::{LINE_MAX, SHORTEST_CLIP, SPOKEN, Speech, meant, speech_cost_micro_usd};
use crate::agent::{self, Memory, Model, Models, Outside, PRODUCER, prompt_turn};
use crate::audio::capture::Recording;
use crate::command::{At, Author, Command, Session, Transaction, apply_tx};
use crate::conductor::spawn;
use crate::engine::registry::Registry;
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Item, Reply, Request, ToolCall};
use crate::llm::mock::{MockBackend, calls, says};
use crate::llm::stt::{cost_micro_usd, multipart, transcript};
use crate::model::TrackId;

// ─── the transcription request and what speech costs ──────────────────────────

#[test]
fn a_clip_is_sent_as_a_model_and_a_wav_file() {
    let body = multipart("XYZ", "gpt-transcribe", b"RIFFdata");
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "--XYZ\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ngpt-transcribe\r\n\
         --XYZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\n\
         Content-Type: audio/wav\r\n\r\nRIFFdata\r\n--XYZ--\r\n"
    );
    // The clip's bytes go in as they are.
    let binary = multipart("B", "m", &[0, 255, 13, 10]);
    assert!(binary.windows(4).any(|w| w == [0, 255, 13, 10]));
}

#[test]
fn the_answer_is_the_words_or_the_reason_there_are_none() {
    let said = json!({ "text": "  Add a kick drum. ", "languages": [{ "code": "en" }] });
    assert_eq!(transcript(200, &said), Ok("Add a kick drum.".into()));
    assert_eq!(transcript(200, &json!({ "text": "" })), Ok(String::new()));
    let refused = json!({ "error": { "message": "Invalid file format." } });
    assert_eq!(
        transcript(400, &refused),
        Err("transcription failed (400): Invalid file format.".into())
    );
    // An error status is an error even with words in the body.
    assert!(transcript(500, &said).is_err());
    assert_eq!(
        transcript(200, &Value::Null),
        Err("transcription failed (200): no transcript in the answer".into())
    );
}

#[test]
fn speech_is_billed_by_its_length() {
    // Half a cent a minute or so: three seconds are a fraction of a cent.
    assert_eq!(cost_micro_usd(60.0, 0.0045), 4500);
    assert_eq!(cost_micro_usd(3.0, 0.0045), 225);
    assert_eq!(cost_micro_usd(-1.0, 0.0045), 0);
    // Twenty dollars a million tokens: a line of 150 tokens is 0.3 cents.
    assert_eq!(speech_cost_micro_usd(150, 20.0), 3000);
    assert_eq!(speech_cost_micro_usd(0, 20.0), 0);
    let cfg = crate::config::get();
    assert_eq!(
        (cfg.stt_model.as_str(), cfg.stt_price_per_minute),
        ("openai:gpt-transcribe", 0.0045)
    );
    assert_eq!(cfg.tts_price, 20.0);
}

// ─── the say tool ─────────────────────────────────────────────────────────────

fn tool(stage: &mut Stage, name: &str, args: Value) -> (bool, String) {
    let world = World {
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        device_dir: std::path::Path::new("/nonexistent"),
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

fn session(list: Value) -> Session {
    let tx = Transaction {
        author: Author::User,
        label: "setup".into(),
        at: At::Now,
        cmds: serde_json::from_value::<Vec<Command>>(list).unwrap(),
    };
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

#[test]
fn the_producer_has_the_say_tool_only_when_given_one() {
    assert!(!producer_tools().iter().any(|t| t.name == "say"));
    assert!(!player_tools().iter().any(|t| t.name == "say"));
    assert_eq!(say_tool().name, "say");
}

#[test]
fn a_spoken_line_gets_a_voice_track_and_waits_for_the_turn() {
    let mut stage = Stage::new(Session::default(), Author::Agent(PRODUCER.into()));
    let (ok, text) = tool(
        &mut stage,
        "say",
        json!({ "text": "  Here is your beat. " }),
    );
    assert!(ok && text.contains("once this turn is over"), "{text}");
    // No voice track yet: the turn makes one, without an instrument.
    let tracks = &stage.session.project.tracks;
    assert_eq!((tracks.len(), tracks[0].name.as_str()), (1, "Voice"));
    assert!(tracks[0].instrument.is_none());
    assert_eq!(stage.cmds.len(), 1);
    assert_eq!(
        stage.effects,
        [Effect::Say {
            track: TrackId(0),
            text: "Here is your beat.".into(),
        }]
    );
    // A second line goes to the same track; a third is too much for a turn.
    assert!(tool(&mut stage, "say", json!({ "text": "And a bass." })).0);
    assert_eq!((stage.cmds.len(), stage.effects.len()), (1, 2));
    let (ok, why) = tool(&mut stage, "say", json!({ "text": "And more." }));
    assert!(!ok && why.contains("at most 2 lines"), "{why}");

    // A line is short: speech is billed by its length.
    let long = "x".repeat(LINE_MAX + 1);
    let (ok, why) = tool(&mut stage, "say", json!({ "text": long }));
    assert!(!ok && why.contains("at most 300 characters"), "{why}");
    let (ok, _) = tool(&mut stage, "say", json!({ "text": "" }));
    assert!(!ok);
    assert_eq!(stage.effects.len(), 2);
}

#[test]
fn the_voice_track_is_one_without_an_instrument() {
    // A track called Voice that plays a plugin cannot take speech: another
    // one is made.  One that is free is used, whatever its capitals.
    let taken = session(json!([
        { "cmd": "add_track", "name": "Voice", "role": "lead" },
        { "cmd": "set_instrument", "track": 0, "plugin": "clap:vocoder" },
    ]));
    let mut stage = Stage::new(taken, Author::Agent(PRODUCER.into()));
    assert!(tool(&mut stage, "say", json!({ "text": "Hello." })).0);
    assert_eq!(stage.session.project.tracks.len(), 2);
    assert!(matches!(
        stage.effects[0],
        Effect::Say {
            track: TrackId(1),
            ..
        }
    ));

    let free = session(json!([
        { "cmd": "add_track", "name": "Drums", "role": "drums" },
        { "cmd": "add_track", "name": "VOICE", "role": "other" },
    ]));
    let mut stage = Stage::new(free, Author::Agent(PRODUCER.into()));
    assert!(tool(&mut stage, "say", json!({ "text": "Hello." })).0);
    assert!(stage.cmds.is_empty());
    assert!(matches!(
        stage.effects[0],
        Effect::Say {
            track: TrackId(1),
            ..
        }
    ));

    // A player does not speak.
    let mut player = Stage::for_player(Session::default(), "Drummer");
    let (ok, _) = tool(&mut player, "say", json!({ "text": "Hello." }));
    assert!(!ok && player.effects.is_empty());
}

/// Answers once, and remembers which tools each request offered.
struct Offered(Arc<Mutex<Vec<Vec<String>>>>);

impl ChatBackend for Offered {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        let names = request.tools.iter().map(|t| t.name.clone()).collect();
        self.0.lock().unwrap().push(names);
        Ok(says("Done."))
    }
}

#[test]
fn a_turn_offers_say_while_a_voice_is_chosen() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let offered = Arc::new(Mutex::new(Vec::new()));
    for speaks in [false, true] {
        let mut memory = Memory {
            speaks,
            ..Memory::default()
        };
        prompt_turn(
            &mut Offered(offered.clone()),
            &conductor,
            &[],
            &Outside::new(None, "/nonexistent".into()).without_provider(),
            &mut memory,
            "hello",
            &Default::default(),
        );
    }
    let offered = offered.lock().unwrap();
    let has_say = |round: usize| offered[round].iter().any(|name| name == "say");
    assert!(!has_say(0) && has_say(1));
}

// ─── through the band leader ──────────────────────────────────────────────────

/// What was synthesized (text and voice) and what was played where.
#[derive(Default)]
struct Heard {
    synthesized: Mutex<Vec<(String, String)>>,
    played: Mutex<Vec<(TrackId, Speech)>>,
}

/// No provider and no engine: speech is a short ramp, and what the user
/// says is always `words`.
fn outside(heard: Arc<Heard>, words: Result<&'static str, &'static str>) -> Outside {
    let (synth, player) = (heard.clone(), heard);
    Outside {
        synth: Arc::new(move |text, voice| {
            let mut made = synth.synthesized.lock().unwrap();
            made.push((text.to_string(), voice.to_string()));
            Ok(Speech {
                samples: vec![0.0, 0.5, 1.0],
                rate: 24_000,
            })
        }),
        speak: Arc::new(move |track, speech, _| {
            player.played.lock().unwrap().push((track, speech));
            Ok(())
        }),
        hear: Arc::new(move |_| words.map(str::to_string).map_err(str::to_string)),
        ..Outside::new(None, "/nonexistent".into())
    }
}

fn scripted(script: fn() -> Vec<Result<Reply, BackendError>>) -> Models {
    Arc::new(move |_, _| Model {
        backend: Box::new(MockBackend::scripted(script())),
        name: "scripted".into(),
        note: None,
        mock: false,
    })
}

fn until(agents: &agent::Handle, what: &str, done: &dyn Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        let lines = agents.status(|s| s.lines.clone());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "no {what}: {lines:#?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn clip(seconds: f32) -> Recording {
    Recording {
        sample_rate: 16_000,
        samples: vec![0.1; (seconds * 16_000.0) as usize],
    }
}

#[test]
fn a_clip_is_meant_from_the_shortest_length_on() {
    assert!(!meant(&clip(0.1)));
    assert!(meant(&clip(SHORTEST_CLIP)));
    assert!(!meant(&clip(0.0)));
}

fn speaks() -> Vec<Result<Reply, BackendError>> {
    vec![
        Ok(calls(&[("say", json!({ "text": "Here is your beat." }))])),
        Ok(says("Said it.")),
    ]
}

#[test]
fn a_line_is_spoken_in_the_chosen_voice_on_the_voice_track() {
    let heard = Arc::new(Heard::default());
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        scripted(speaks),
        outside(heard.clone(), Ok("")),
    );
    let said = |text: &str| agents.status(|s| s.lines.iter().any(|l| l.text.contains(text)));
    agents.set_voice(Some("cedar"));
    until(&agents, "voice", &|| {
        agents.status(|s| s.voice.as_deref() == Some("cedar"))
    });
    agents.prompt("tell me when it is done");
    until(&agents, "spoken line", &|| {
        !heard.played.lock().unwrap().is_empty()
    });
    assert!(said("(aloud) Here is your beat."));
    assert_eq!(
        *heard.synthesized.lock().unwrap(),
        [("Here is your beat.".to_string(), "cedar".to_string())]
    );
    // It went to the voice track the turn made.
    let view = conductor.view();
    let voice = &view.session.project.tracks[0];
    assert_eq!(
        (voice.name.as_str(), voice.instrument.is_none()),
        ("Voice", true)
    );
    let played = heard.played.lock().unwrap();
    assert_eq!((played[0].0, played[0].1.rate), (voice.id, 24_000));
}

#[test]
fn nothing_is_spoken_without_a_chosen_voice() {
    // A model that calls say although it was not offered: the line is
    // staged, and dropped when the turn has landed.
    let heard = Arc::new(Heard::default());
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let agents = agent::spawn_with(
        conductor,
        Registry::default(),
        scripted(speaks),
        outside(heard.clone(), Ok("")),
    );
    agents.prompt("say something");
    until(&agents, "the answer", &|| {
        agents.status(|s| !s.busy && s.lines.iter().any(|l| l.text == "Said it."))
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(heard.synthesized.lock().unwrap().is_empty());
    assert!(agents.status(|s| !s.lines.iter().any(|l| l.text.contains("(aloud)"))));
}

/// Echoes the end of the request it was given.
struct Echo;

impl ChatBackend for Echo {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        let Some(Item::User(opening)) = request.items.first() else {
            panic!("no opening")
        };
        let asked = opening.rsplit("The user asks:\n").next().unwrap();
        Ok(says(&format!("You asked: {}", asked.replace('\n', " / "))))
    }
}

#[test]
fn what_the_user_says_becomes_a_prompt_marked_as_spoken() {
    let models: Models = Arc::new(|_, _| Model {
        backend: Box::new(Echo),
        name: "echo".into(),
        note: None,
        mock: false,
    });
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let epoch = conductor.view().epoch();
    let heard = Arc::new(Heard::default());
    let agents = agent::spawn_with(
        conductor,
        Registry::default(),
        models,
        outside(heard, Ok("add a kick drum")),
    );
    let lines = || agents.status(|s| s.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>());
    // A slip of the finger is not a request.
    agents.hear(epoch, clip(0.1));
    let heard = agents.hear(epoch, clip(1.5));
    until(&agents, "the answer", &|| {
        lines().len() >= 2 && agents.status(|s| !s.busy)
    });
    // The talk attempt hears that its clip became a request, and how that
    // request's turn ended.
    let asked = heard.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    let (landed, said) = asked.answer.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(landed);
    assert!(
        said.iter()
            .any(|l| l.text.starts_with("You asked: add a kick drum")),
        "{said:?}"
    );
    // The panel shows the words; the Producer is also told they were spoken.
    assert_eq!(lines()[0], "add a kick drum");
    assert!(
        lines()
            .iter()
            .any(|l| l.starts_with("You asked: add a kick drum / (The user said this aloud.)")),
        "{:?}",
        lines()
    );
    assert!(SPOKEN.starts_with('\n'));
    assert!(agents.status(|s| !s.hearing));
}

#[test]
fn a_clip_that_cannot_be_heard_says_why() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let failing = outside(Arc::new(Heard::default()), Err("the service is away"));
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        scripted(speaks),
        failing,
    );
    let why = agents.hear(conductor.view().epoch(), clip(1.0));
    let said = |text: &str| agents.status(|s| s.lines.iter().any(|l| l.text.contains(text)));
    until(&agents, "the reason", &|| {
        said("Could not hear you: the service is away.")
    });
    // The talk attempt hears the same reason, for the ask line.
    let why = why.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(why.unwrap_err(), "Could not hear you: the service is away.");

    // Silence is transcribed to nothing, which is not a prompt.
    let silent = outside(Arc::new(Heard::default()), Ok(""));
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        scripted(speaks),
        silent,
    );
    let why = agents.hear(conductor.view().epoch(), clip(1.0));
    let said = |text: &str| agents.status(|s| s.lines.iter().any(|l| l.text.contains(text)));
    until(&agents, "the note", &|| said("Heard no words."));
    let why = why.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(why.unwrap_err(), "Heard no words.");

    // Without a provider, speech in both directions says so.
    let offline = Outside::new(None, "/nonexistent".into()).without_provider();
    let why = (offline.hear)(&clip(1.0)).unwrap_err();
    assert!(why.contains("needs a model provider"), "{why}");
    assert!((offline.synth)("Hello.", "cedar").is_err());
    // And without an engine nothing can be played.
    let silence = Speech {
        samples: vec![0.0; 8],
        rate: 24_000,
    };
    assert!((offline.speak)(TrackId(0), silence, None).is_err());
}

#[test]
fn a_clip_heard_once_another_project_is_open_is_refused_not_asked() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let opener = conductor.clone();
    let outside = Outside {
        // Another project opens while the clip is made into words.
        hear: Arc::new(move |_| {
            let opened = opener.open(Session::default(), vec![], Author::Api, "Open");
            opened.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok("set the tempo to 97".into())
        }),
        ..Outside::new(None, "/nonexistent".into()).without_provider()
    };
    let epoch = conductor.view().epoch();
    let agents = agent::spawn_with(conductor, Registry::default(), scripted(speaks), outside);
    let heard = agents.hear(epoch, clip(1.0));
    let why = heard.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        why.unwrap_err(),
        "What you said was for the project before; say it again."
    );
    assert!(
        agents.status(|s| s.lines.iter().all(|l| l.who != agent::Who::You)),
        "the Producer was asked"
    );
}

#[test]
fn a_clip_sent_before_open_and_dequeued_afterwards_cannot_change_the_new_project() {
    let wait = Duration::from_secs(5);
    let (at_factory, factory_entered) = crossbeam_channel::bounded(1);
    let (resume, gate) = crossbeam_channel::bounded(1);
    let first = Mutex::new(Some((at_factory, gate)));
    let models: Models = Arc::new(move |_, _| {
        if let Some((entered, gate)) = first.lock().unwrap().take() {
            entered.send(()).unwrap();
            gate.recv_timeout(wait).expect("release the band leader");
        }
        Model {
            backend: Box::new(MockBackend::scripted(vec![
                Ok(calls(&[("set_tempo", json!({ "bpm": 97 }))])),
                Ok(says("97 it is.")),
            ])),
            name: "stand-in".into(),
            note: None,
            mock: true,
        }
    });
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        models,
        outside(Arc::new(Heard::default()), Ok("set the tempo to 97")),
    );
    // Jam chooses its model on the leader thread. The stand-in refuses the jam
    // when released, so no jam worker can edit either project.
    agents.jam(true);
    factory_entered.recv_timeout(wait).expect("leader is held");
    let original = conductor.view().epoch();
    let heard = agents.hear(original, clip(1.0));
    conductor
        .open(Session::default(), vec![], Author::Api, "Open B")
        .recv_timeout(wait)
        .expect("open B");
    assert_ne!(conductor.view().epoch(), original);
    resume.send(()).unwrap();
    let outcome = heard.recv_timeout(wait).expect("heard result");
    if let Ok(asked) = &outcome {
        asked
            .answer
            .recv_timeout(wait)
            .expect("spoken turn finished");
    }
    assert_eq!(
        conductor.view().session.project.tempo.bpm,
        120.0,
        "the recording submitted in A edited B"
    );
    assert_eq!(
        outcome.unwrap_err(),
        "What you said was for the project before; say it again."
    );
}

#[test]
fn a_clip_of_a_project_no_longer_open_is_refused_before_it_is_transcribed() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let transcribed = Arc::new(Mutex::new(0));
    let count = transcribed.clone();
    let outside = Outside {
        hear: Arc::new(move |_| {
            *count.lock().unwrap() += 1;
            Ok("set the tempo to 97".into())
        }),
        ..Outside::new(None, "/nonexistent".into()).without_provider()
    };
    let said_in = conductor.view().epoch();
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        scripted(speaks),
        outside,
    );
    let opened = conductor.open(Session::default(), vec![], Author::Api, "Open");
    opened.recv_timeout(Duration::from_secs(2)).unwrap();
    let heard = agents.hear(said_in, clip(1.0));
    let why = heard.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        why.unwrap_err(),
        "What you said was for the project before; say it again."
    );
    assert_eq!(
        *transcribed.lock().unwrap(),
        0,
        "it was sent to be transcribed"
    );
}

#[test]
fn a_spoken_request_still_waiting_when_another_project_opens_says_why_it_ends() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    // The typed request before it keeps the Producer busy for a while.
    let slow = crate::llm::mock::Scripted {
        reply: says("One."),
        delay: Duration::from_millis(500),
    };
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        agent::scripted_models(vec![slow], vec![]),
        outside(Arc::new(Heard::default()), Ok("set the tempo to 97")),
    );
    let _typed = agents.ask("one");
    let spoken = agents.hear(conductor.view().epoch(), clip(1.0));
    let spoken = spoken
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(agents.status(|s| s.busy), "the spoken request waits");
    let opened = conductor.open(Session::default(), vec![], Author::Api, "Open");
    opened.recv_timeout(Duration::from_secs(2)).unwrap();
    let (landed, lines) = spoken.answer.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!landed);
    assert_eq!(
        lines.last().map(|l| l.text.as_str()),
        Some("What you said was for the project before; say it again.")
    );
}

// ─── against the real services ────────────────────────────────────────────────

/// One line there and back: the speech model says it, the transcription
/// model hears it.  Billed: under a cent (held under 5).  Needs
/// OPENAI_API_KEY.
#[test]
#[ignore = "bills one spoken line and its transcription (OPENAI_API_KEY from env or .env)"]
fn live_a_spoken_line_is_heard_again() {
    use crate::agent::voice::{synthesize, transcribe};
    use crate::llm::backend::session_spent_usd;
    use crate::llm::tts::same_words;

    let line = "Add a kick drum on every beat.";
    let before = session_spent_usd();
    let speech = synthesize(line, "cedar").expect("speech");
    let spoke = session_spent_usd() - before;
    let seconds = speech.samples.len() as f32 / speech.rate as f32;
    let peak = speech
        .samples
        .iter()
        .fold(0.0f32, |max, s| max.max(s.abs()));
    println!(
        "spoken: {seconds:.1} s at {} Hz, peak {peak:.2}, ${spoke:.4}",
        speech.rate
    );
    assert!((0.8..8.0).contains(&seconds), "{seconds} s");
    assert!(peak > 0.05, "peak {peak}");

    let clip = Recording {
        sample_rate: speech.rate,
        samples: speech.samples,
    };
    let words = transcribe(&clip).expect("words");
    let spent = session_spent_usd() - before;
    println!("heard: {words:?}, ${:.4}; both ${spent:.4}", spent - spoke);
    assert!(same_words(&words, line), "heard {words:?}");
    assert!(spent < 0.05, "one line there and back cost ${spent:.4}");
}
