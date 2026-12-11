// ─── tests/senses_tests.rs ────────────────────────────────────────────────────
// What agents perceive: the listening report and its tool, the project's
// brief, and what the user changed since an agent's last jam turn.  No
// network, no audio device.

use std::cell::RefCell;
use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use crate::agent::listen::report;
use crate::agent::tools::{PluginInfo, Stage, World, player_tools, producer_tools, run_tool};
use crate::agent::{Ears, Memory, Outside, PRODUCER, jam, prompt_turn};
use crate::command::digest::{LogEntry, describe, summarize};
use crate::command::{
    Applied, At, Author, BRIEF_MAX, Command, Refusal, Session, Transaction, apply_tx,
};
use crate::conductor::spawn;
use crate::engine::supervisor::{ListenPoint, Listened};
use crate::llm::chat::{Item, ToolCall};
use crate::llm::mock::{MockBackend, calls, says};
use crate::model::{BusId, Project, TrackId};

const RATE: u32 = 48_000;
/// A bar at 120 BPM in 4/4.
const BAR: f32 = 2.0;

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

fn both(sample: f32) -> [f32; 2] {
    [sample, sample]
}

/// The four band levels of a report, lowest band first.
fn bands(text: &str) -> Vec<f32> {
    let line = text.lines().find(|l| l.starts_with("Bands")).unwrap();
    let levels = line.trim_end_matches('.').split(", ").skip(1);
    levels
        .map(|part| part.rsplit(' ').next().unwrap().parse().unwrap())
        .collect()
}

// ─── the listening report ─────────────────────────────────────────────────────

#[test]
fn silence_is_called_silence() {
    let quiet = report("The master", &heard(4.0, |_| [0.0, 0.0]), BAR);
    assert_eq!(
        quiet,
        "The master, the last 4.0 s (2.0 bars): silence. Nothing sounded here."
    );
    // Nothing kept at all reads the same way.
    let nothing = Listened {
        sample_rate: RATE,
        frames: Vec::new(),
    };
    assert!(report("track 1 \"Pad\"", &nothing, BAR).ends_with("silence. Nothing sounded here."));
}

#[test]
fn a_held_low_note_reads_as_level_band_and_note() {
    let text = report(
        "track 2 \"Bass\"",
        &heard(4.0, |t| both(sine(110.0, 0.25, t))),
        BAR,
    );
    assert!(
        text.starts_with("track 2 \"Bass\", the last 4.0 s (2.0 bars):\n"),
        "{text}"
    );
    // A sine at a quarter of full scale: -12 dBFS peak, 3 dB less on average.
    assert!(
        text.contains("Level: peak -12.0 dBFS, average -15.1 dBFS.\n"),
        "{text}"
    );
    let levels = bands(&text);
    assert_eq!(levels.len(), 4);
    // All of it is in the 80 to 250 Hz band, and next to nothing elsewhere.
    assert_eq!(levels[1], -15.0, "{levels:?}");
    assert!(
        levels[0] < -60.0 && levels[2] < -60.0 && levels[3] < -60.0,
        "{levels:?}"
    );
    assert!(text.contains("Stereo: mono, centred.\n"), "{text}");
    assert!(
        text.contains("Lowest strong pitch: A2 (110 Hz).\n"),
        "{text}"
    );
    // One note is no chord, and a held note has no rhythm.
    assert!(!text.contains("triad"), "{text}");
    assert!(
        text.ends_with("Rhythm: about 0 onsets per bar.\n"),
        "{text}"
    );
    assert!(!text.contains('\u{2014}'));
}

#[test]
fn a_triad_is_named() {
    let chord = |t| {
        both(
            [220.0, 277.18, 329.63]
                .map(|hz| sine(hz, 0.15, t))
                .iter()
                .sum(),
        )
    };
    let text = report("The master", &heard(4.0, chord), BAR);
    assert!(text.contains("Closest triad: A major.\n"), "{text}");
    let minor = |t| {
        both(
            [220.0, 261.63, 329.63]
                .map(|hz| sine(hz, 0.15, t))
                .iter()
                .sum(),
        )
    };
    let text = report("The master", &heard(4.0, minor), BAR);
    assert!(text.contains("Closest triad: A minor.\n"), "{text}");
    assert!(
        text.contains("Lowest strong pitch: A3 (220 Hz).\n"),
        "{text}"
    );

    // One note with overtones is no chord, and neither is a cluster.
    let saw = |t| {
        both(
            (1..=8)
                .map(|n| sine(110.0 * n as f32, 0.2 / n as f32, t))
                .sum(),
        )
    };
    let text = report("The master", &heard(4.0, saw), BAR);
    assert!(!text.contains("triad"), "{text}");
    assert!(
        text.contains("Lowest strong pitch: A2 (110 Hz).\n"),
        "{text}"
    );
    let cluster = |t| {
        both(
            [261.63, 293.66, 329.63, 349.23, 392.0]
                .map(|hz| sine(hz, 0.1, t))
                .iter()
                .sum(),
        )
    };
    let text = report("The master", &heard(4.0, cluster), BAR);
    assert!(!text.contains("triad"), "{text}");

    // A low note is told from its neighbours: E1 is 41.2 Hz, F1 43.7 Hz.
    let low = report("The master", &heard(4.0, |t| both(sine(41.2, 0.3, t))), BAR);
    assert!(low.contains("Lowest strong pitch: E1 (41 Hz).\n"), "{low}");
    assert_eq!(bands(&low)[0], -13.0, "{low}");
}

#[test]
fn hits_are_counted_per_bar_of_the_project() {
    // A short burst on every beat at 120 BPM.
    let beat = |t: f32| {
        both(if (t + 0.25) % 0.5 < 0.03 {
            sine(1000.0, 0.5, t)
        } else {
            0.0
        })
    };
    let text = report("track 0 \"Drums\"", &heard(4.0, beat), BAR);
    assert!(
        text.ends_with("Rhythm: about 4 onsets per bar.\n"),
        "{text}"
    );
    // The same sound in a project at half the tempo has bars twice as long.
    let text = report("track 0 \"Drums\"", &heard(4.0, beat), 2.0 * BAR);
    assert!(
        text.starts_with("track 0 \"Drums\", the last 4.0 s (1.0 bars)"),
        "{text}"
    );
    assert!(
        text.ends_with("Rhythm: about 8 onsets per bar.\n"),
        "{text}"
    );
}

#[test]
fn width_side_and_full_scale_are_put_in_words() {
    let stereo = |frame: fn(f32) -> [f32; 2]| {
        let text = report("The master", &heard(2.0, frame), BAR);
        let line = text.lines().find(|l| l.starts_with("Stereo")).unwrap();
        line.to_string()
    };
    assert_eq!(
        stereo(|t| [sine(440.0, 0.3, t), 0.0]),
        "Stereo: only on the left."
    );
    assert_eq!(
        stereo(|t| [0.0, sine(440.0, 0.3, t)]),
        "Stereo: only on the right."
    );
    assert_eq!(
        stereo(|t| [sine(440.0, 0.3, t), -sine(440.0, 0.3, t)]),
        "Stereo: out of phase (it thins out or vanishes in mono), centred."
    );
    assert_eq!(
        stereo(|t| [sine(440.0, 0.4, t), sine(440.0, 0.2, t)]),
        "Stereo: mono, 33 % to the left."
    );
    // Out of phase is not silence: the level comes from both channels.
    let thin = report(
        "The master",
        &heard(2.0, |t| [sine(440.0, 0.3, t), -sine(440.0, 0.3, t)]),
        BAR,
    );
    assert!(thin.contains("Level: peak -10.5 dBFS"), "{thin}");
    let loud = report(
        "The master",
        &heard(2.0, |t| both(sine(440.0, 1.0, t))),
        BAR,
    );
    assert!(
        loud.contains("(at full scale: it clips or the limiter is working)"),
        "{loud}"
    );
}

// ─── the listen tool ──────────────────────────────────────────────────────────

fn cmds(list: Value) -> Vec<Command> {
    serde_json::from_value(list).unwrap()
}

fn run(session: Session, author: Author, list: Value) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds: cmds(list),
    };
    apply_tx(session, &tx, 0)
}

/// Drums (track 0), Bass (track 2, the Bassist's) and a bus (4), playing.
fn mix() -> Session {
    let setup = json!([
        { "cmd": "add_track", "name": "Drums", "role": "drums" },
        { "cmd": "add_clip", "track": 0, "launch": true },
        { "cmd": "add_track", "name": "Bass", "role": "bass" },
        { "cmd": "add_clip", "track": 2, "launch": true },
        { "cmd": "add_bus", "name": "Room" },
        { "cmd": "set_owner", "track": 2, "owner": "Bassist" },
        { "cmd": "play" },
    ]);
    run(Session::default(), Author::User, setup)
        .unwrap()
        .session
}

/// Call `listen` on `stage`; `asked` collects what the engine was asked for.
fn listen(
    stage: &mut Stage,
    args: Value,
    asked: &RefCell<Vec<(ListenPoint, f32)>>,
) -> (bool, String) {
    let ears = |at, seconds| {
        asked.borrow_mut().push((at, seconds));
        // A bar of 4/4 at 120 BPM.
        Ok((heard(seconds, |t| both(sine(110.0, 0.25, t))), 2.0))
    };
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &[],
        listen: &ears,
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let call = ToolCall {
        id: "c".into(),
        name: "listen".into(),
        args,
    };
    let result = run_tool(stage, &world, &call);
    (result.ok, result.content)
}

#[test]
fn listen_names_the_point_and_asks_the_engine_for_it() {
    let mut stage = Stage::new(mix(), Author::Agent(PRODUCER.into()));
    let asked = RefCell::new(Vec::new());
    let (ok, master) = listen(
        &mut stage,
        json!({ "track": null, "bus": null, "seconds": 4 }),
        &asked,
    );
    assert!(
        ok && master.starts_with("The master, the last 4.0 s (2.0 bars):"),
        "{master}"
    );
    let (ok, bass) = listen(
        &mut stage,
        json!({ "track": 2, "bus": null, "seconds": 2 }),
        &asked,
    );
    assert!(
        ok && bass.starts_with("track 2 \"Bass\", the last 2.0 s (1.0 bars):"),
        "{bass}"
    );
    let (ok, room) = listen(
        &mut stage,
        json!({ "track": null, "bus": 4, "seconds": 99 }),
        &asked,
    );
    assert!(
        ok && room.starts_with("bus 4 \"Room\", the last 8.0 s"),
        "{room}"
    );
    assert_eq!(
        *asked.borrow(),
        [
            (ListenPoint::Master, 4.0),
            (ListenPoint::Track(TrackId(2)), 2.0),
            (ListenPoint::Bus(BusId(4)), 8.0),
        ]
    );
    // Listening changes nothing.
    assert!(stage.cmds.is_empty());

    // What cannot be meant is refused before the engine is asked.
    for (args, why) in [
        (json!({ "track": 2, "bus": 4, "seconds": 4 }), "not both"),
        (
            json!({ "track": 9, "bus": null, "seconds": 4 }),
            "there is no track 9",
        ),
        (
            json!({ "track": null, "bus": 9, "seconds": 4 }),
            "there is no bus 9",
        ),
    ] {
        let (ok, text) = listen(&mut stage, args, &asked);
        assert!(!ok && text.contains(why), "{text}");
    }
    assert_eq!(asked.borrow().len(), 3);
}

#[test]
fn a_player_listens_too_but_only_the_producer_writes_the_brief() {
    let has =
        |tools: &[crate::llm::chat::ToolDef], name: &str| tools.iter().any(|t| t.name == name);
    let (producer, player) = (producer_tools(), player_tools());
    assert!(has(&producer, "listen") && has(&player, "listen"));
    assert!(has(&producer, "set_brief") && !has(&player, "set_brief"));
    // Another player's track can be heard, though not written.
    let mut stage = Stage::for_player(mix(), "Bassist");
    let asked = RefCell::new(Vec::new());
    let (ok, drums) = listen(
        &mut stage,
        json!({ "track": 0, "bus": null, "seconds": 1 }),
        &asked,
    );
    assert!(ok && drums.starts_with("track 0 \"Drums\""), "{drums}");
}

/// No engine but these ears, and a home that does not exist.
fn outside(ears: Ears) -> Outside {
    Outside {
        ears,
        ..Outside::new(None, "/nonexistent".into())
    }
}

/// One Producer turn that only listens to `args`; returns what it was told.
fn told(session: Session, ears: Ears, args: Value) -> String {
    let conductor = spawn(session, Box::new(|_| true)).0;
    let mut backend = MockBackend::scripted([Ok(calls(&[("listen", args)])), Ok(says("Heard."))]);
    prompt_turn(
        &mut backend,
        &conductor,
        &[],
        &outside(ears),
        &mut Memory::default(),
        "how does it sound?",
        &AtomicBool::new(false),
    );
    let Some(Item::Results(results)) = backend.seen[1].last() else {
        panic!("no tool result was sent back")
    };
    results[0].content.clone()
}

#[test]
fn an_agent_hears_the_live_project_or_is_told_why_not() {
    let sounding: Ears = Arc::new(|_, seconds| Ok(heard(seconds, |t| both(sine(110.0, 0.25, t)))));
    let master = json!({ "track": null, "bus": null, "seconds": 1 });
    // Playing: the report.
    let text = told(mix(), sounding.clone(), master.clone());
    assert!(text.starts_with("The master, the last 1.0 s"), "{text}");
    // Stopped: nothing to hear, and the engine is not kept waiting.
    let stopped = run(mix(), Author::User, json!([{ "cmd": "stop" }]))
        .unwrap()
        .session;
    let never: Ears = Arc::new(|_, _| panic!("asked the engine while stopped"));
    let text = told(stopped, never, master.clone());
    assert!(text.contains("the song is stopped"), "{text}");
    // Without an audio device the engine's own answer is passed on.
    let text = told(mix(), crate::agent::ears(None), master);
    assert!(text.contains("without an audio device"), "{text}");
}

#[test]
fn a_track_made_in_this_turn_does_not_sound_yet() {
    let conductor = spawn(mix(), Box::new(|_| true)).0;
    let never: Ears = Arc::new(|_, _| panic!("asked the engine for a track it does not have"));
    let mut backend = MockBackend::scripted([
        Ok(calls(&[(
            "add_track",
            json!({ "name": "Pad", "role": "pad" }),
        )])),
        Ok(calls(&[(
            "listen",
            json!({ "track": 5, "bus": null, "seconds": 1 }),
        )])),
        Ok(says("Added a pad.")),
    ]);
    let outcome = prompt_turn(
        &mut backend,
        &conductor,
        &[],
        &outside(never),
        &mut Memory::default(),
        "add a pad",
        &AtomicBool::new(false),
    );
    let Some(Item::Results(results)) = backend.seen[2].last() else {
        panic!("no tool result was sent back")
    };
    assert!(
        results[0].content.contains("does not sound yet"),
        "{}",
        results[0].content
    );
    assert!(outcome.applied);
}

// ─── the brief ────────────────────────────────────────────────────────────────

#[test]
fn the_brief_is_set_shown_with_the_project_and_bounded() {
    let brief = "  Dub techno around 122 BPM.\nNo hi-hat rolls.  ";
    let set = |text: &str| json!([{ "cmd": "set_brief", "text": text }]);
    let session = run(
        Session::default(),
        Author::Agent(PRODUCER.into()),
        set(brief),
    )
    .unwrap()
    .session;
    assert_eq!(
        session.project.brief,
        "Dub techno around 122 BPM.\nNo hi-hat rolls."
    );
    let summary = summarize(&session.project, &session.perf, None);
    assert!(
        summary.contains("Brief: Dub techno around 122 BPM.\nNo hi-hat rolls.\n"),
        "{summary}"
    );
    // A player sees it with its own track as well.
    let focused = summarize(&mix().project, &mix().perf, Some(TrackId(2)));
    assert!(!focused.contains("Brief:"), "no brief, no line: {focused}");

    let long = "x".repeat(BRIEF_MAX + 1);
    let refused = run(session.clone(), Author::User, set(&long)).unwrap_err();
    assert!(
        refused.to_string().contains("limited to 2000 characters"),
        "{refused}"
    );
    assert!(run(session.clone(), Author::User, set(&"x".repeat(BRIEF_MAX))).is_ok());

    let cleared = run(session.clone(), Author::User, set(" "))
        .unwrap()
        .session;
    assert!(cleared.project.brief.is_empty());
    assert_eq!(
        describe(&cmds(set("anything"))[0], &session.project),
        "rewrote the brief"
    );
    assert_eq!(
        describe(&cmds(set(""))[0], &session.project),
        "cleared the brief"
    );
}

#[test]
fn a_project_without_a_brief_reads_and_writes_as_before() {
    let empty = serde_json::to_value(Project::default()).unwrap();
    assert!(empty.get("brief").is_none());
    let back: Project = serde_json::from_value(empty).unwrap();
    assert_eq!(back, Project::default());
    let with = Project {
        brief: "House.".into(),
        ..Project::default()
    };
    let saved = serde_json::to_value(&with).unwrap();
    assert_eq!(saved["brief"], "House.");
    assert_eq!(serde_json::from_value::<Project>(saved).unwrap(), with);
}

// ─── what the user changed ────────────────────────────────────────────────────

#[test]
fn a_jam_turn_is_told_what_the_user_changed_and_nothing_else() {
    let entry = |rev, author: Author, label: &str, line: &str| LogEntry {
        rev,
        author,
        label: label.into(),
        lines: vec![line.into()],
    };
    let log = [
        entry(
            3,
            Author::User,
            "Delete notes",
            "removed 4 notes from clip 1",
        ),
        entry(
            4,
            Author::Agent("Bassist".into()),
            "Bassist: a touch",
            "added 1 note to clip 3",
        ),
        entry(5, Author::User, "Set tempo", "set the tempo to 126 BPM"),
        entry(6, Author::Mcp, "Mute", "muted track 0"),
    ];
    let edits = jam::user_edits(&log, 3);
    assert!(
        edits.starts_with("\n\nThe user changed this since your last turn."),
        "{edits}"
    );
    assert!(edits.contains("do not put back what was removed"));
    assert!(
        edits.ends_with("- Set tempo: set the tempo to 126 BPM\n- Mute: muted track 0"),
        "{edits}"
    );
    assert!(!edits.contains("Bassist") && !edits.contains("Delete notes"));
    assert!(jam::user_edits(&log, 2).contains("- Delete notes: removed 4 notes from clip 1"));
    // Nothing new: nothing is added to the opening.
    assert_eq!(jam::user_edits(&log, 6), "");
    assert_eq!(jam::user_edits(&[], 0), "");
}

// ─── against the real model ───────────────────────────────────────────────────

/// One real Producer turn that has to listen: the bass plays the kick's
/// note, held and loud, so the kick drowns.  The audio is synthetic and the
/// engine is not involved.  Billed: a few cents (held under 8).  Needs
/// OPENAI_API_KEY.
#[test]
#[ignore = "bills one real Producer turn (OPENAI_API_KEY from env or .env)"]
fn live_producer_listens_and_uncovers_a_masked_kick() {
    use crate::config;
    use crate::llm::backend::{HttpBackend, session_spent_usd};

    let setup = json!([
        { "cmd": "add_track", "name": "Kick", "role": "drums" },
        { "cmd": "add_clip", "track": 0, "launch": true, "notes": [
            { "start": 0, "len": 240, "pitch": 36 }, { "start": 960, "len": 240, "pitch": 36 },
            { "start": 1920, "len": 240, "pitch": 36 }, { "start": 2880, "len": 240, "pitch": 36 },
        ] },
        { "cmd": "add_track", "name": "Bass", "role": "bass" },
        { "cmd": "add_clip", "track": 2, "launch": true, "notes": [
            { "start": 0, "len": 3840, "pitch": 33 },
        ] },
        { "cmd": "play" },
    ]);
    let session = run(Session::default(), Author::User, setup)
        .unwrap()
        .session;
    let conductor = spawn(session, Box::new(|_| true)).0;
    // A kick on every beat: a short thump falling from 110 to 55 Hz.
    let kick = |t: f32| {
        let since = t % 0.5;
        0.12 * (-since * 18.0).exp() * (TAU * (55.0 + 55.0 * (-since * 30.0).exp()) * since).sin()
    };
    // The bass holds A1 with a few overtones, four times as loud.
    let bass = |t: f32| {
        (1..=4)
            .map(|n| sine(55.0 * n as f32, 0.5 / (n * n) as f32, t))
            .sum::<f32>()
    };
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let ears: Ears = Arc::new(move |at, seconds| {
        log.lock().unwrap().push(at);
        Ok(heard(seconds, |t| {
            both(match at {
                ListenPoint::Track(TrackId(0)) => kick(t),
                ListenPoint::Track(_) | ListenPoint::Bus(_) => bass(t),
                ListenPoint::Master => (kick(t) + bass(t)).clamp(-1.0, 1.0),
            })
        }))
    });

    let cfg = config::get();
    let id = config::role_model(cfg, &cfg.roles.producer, &config::selectable_models());
    let mut backend = HttpBackend::for_model(&id, cfg).expect("a usable Producer model");
    let before = session_spent_usd();
    let outcome = prompt_turn(
        &mut backend,
        &conductor,
        &[],
        &outside(ears),
        &mut Memory::default(),
        "I can hardly hear the kick drum any more. Find out why and fix it.",
        &AtomicBool::new(false),
    );
    let spent = session_spent_usd() - before;
    for line in &outcome.lines {
        println!("{:?}: {}", line.who, line.text);
    }
    println!("listened to: {:?}", asked.lock().unwrap());
    let view = conductor.view();
    for entry in view.log.iter() {
        println!("{}: {}", entry.label, entry.lines.join("; "));
    }
    println!(
        "model {id}: {} input + {} output tokens, ${spent:.4}",
        backend.usage.input, backend.usage.output
    );
    assert!(!asked.lock().unwrap().is_empty(), "it never listened");
    assert!(outcome.applied, "nothing was changed");
    let gain = |track: usize| view.session.project.tracks[track].mix.gain;
    assert!(
        gain(1) < 1.0 || gain(0) > 1.0,
        "neither the bass came down nor the kick up: kick {}, bass {}",
        gain(0),
        gain(1)
    );
    assert!(spent < 0.08, "one turn cost ${spent:.4}");
}
