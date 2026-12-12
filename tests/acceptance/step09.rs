//! Step 9: hold F9 or the Talk button to speak to the Producer. A spoken
//! request is carried out and answered aloud. A silent clip is refused.

use serde_json::{Value, json};

use crate::app::{App, Held, Opts};
use crate::producer::{
    ask_next, assert_real_model, assert_stand_in, billed, choose_voice, tempo,
    until_sounded_and_quiet,
};
use crate::sound;

fn script() -> Value {
    json!({
        "producer": [
            { "calls": [["set_tempo", { "bpm": 83 }]] },
            { "text": "The tempo is 83." },
            { "calls": [["set_tempo", { "bpm": 97 }], ["say", { "text": "Ninety-seven it is." }]] },
            { "text": "The tempo is 97." },
        ],
        "heard": ["set the tempo to eighty three", "set the tempo to ninety seven"],
    })
}

fn hold_talk(app: &App) -> Held<'_> {
    let talk = app.hold("F9");
    app.until("the microphone to listen", 5.0, |a| {
        (a.tree().by_id("ask.listening")?.name()? == "Listening").then_some(())
    });
    talk
}

/// Holds F9 while `samples` go into the microphone.
fn say(app: &App, samples: &[f32]) {
    let _talk = hold_talk(app);
    app.speak(samples);
}

fn reset_meters(app: &App) {
    let (status, body) = app.post("/api/meters/reset", json!({}));
    assert_eq!(status, 200, "{body}");
}

#[test]
#[ignore = "drives the window on a virtual display: scripts/acceptance.sh"]
fn ci_09_voice() {
    let app = App::start(Opts {
        script: Some(script()),
        ..Opts::default()
    });
    choose_voice(&app);

    // Shift+F9 is reserved for Record. Releasing Shift mid-chord still belongs to Record.
    let shift = app.hold("shift");
    let f9 = app.hold("F9");
    assert!(app.tree().by_id("ask.listening").is_none());
    drop(shift);
    assert!(app.tree().by_id("ask.listening").is_none());
    drop(f9);

    {
        let _talk = hold_talk(&app);
        let _shift = app.hold("shift");
        assert_eq!(app.by_id("ask.listening").name(), Some("Listening"));
        app.speak(&vec![0.0; sound::RATE as usize]);
    }
    // The ask line says why, as the outcome of that talk attempt.
    app.until("the silent clip refused at the line", 10.0, |a| {
        let why = a.tree().by_id("ask.error")?.name()?.to_owned();
        (why == "Could not hear you: the clip is silent.").then_some(())
    });
    assert_eq!(tempo(&app), Some(120.0));

    say(&app, &sound::sine(220.0, 1.0));
    app.until("the command spoken through F9", 20.0, |a| {
        (tempo(a) == Some(83.0)).then_some(())
    });

    reset_meters(&app);
    let recording = app.start_recording();
    app.resize(800, 500);
    let talk = app.by_id("ask.talk");
    app.drag_then(&talk, 0.0, 0.0, || {
        app.until("the Talk button opens the microphone", 5.0, |a| {
            (a.tree().by_id("ask.listening")?.name()? == "Listening").then_some(())
        });
        app.speak(&sound::sine(330.0, 1.0));
        app.right_click(&talk);
        assert!(
            app.tree().by_id("ask.listening").is_some(),
            "releasing the secondary button stopped the primary Talk hold"
        );
        assert_eq!(tempo(&app), Some(83.0), "submitted before primary release");
    });
    app.until("the command spoken through the Talk button", 20.0, |a| {
        (tempo(a) == Some(97.0)).then_some(())
    });
    assert_stand_in(&app);
    until_sounded_and_quiet(&app, "the Producer's answer", 20.0);
    let heard = app.stop_recording(recording);
    // The stand-in speaks as half a second of 880 Hz.
    let answer = sound::loudest(&heard, sound::RATE as usize / 5);
    let peak = sound::peak(answer);
    assert!(peak > 0.01, "the answer is silent (peak {peak})");
    let hz = sound::pitch_hz(answer, sound::RATE).expect("a pitch in the answer");
    assert!((hz - 880.0).abs() < 8.8, "the answer sounds at {hz} Hz");
}

#[test]
#[ignore = "uses two windows on a private display and microphone: scripts/acceptance.sh"]
fn local_09_minimized_talk() {
    let app = App::start(Opts {
        script: Some(script()),
        ..Opts::default()
    });
    let peer = app.peer(Opts::default());
    let silence = vec![0.0; sound::RATE as usize];
    let talk = app.by_id("ask.talk");
    app.drag_then(&talk, 0.0, 0.0, || {
        app.by_id("ask.listening");
        app.speak(&silence);
        app.release_over_peer_while_minimized(&peer);
        app.speak(&sound::sine(330.0, 1.0));
        assert!(app.tree().by_id("ask.listening").is_none());
    });
    app.click(&app.by_id("ask.input"));
    say(&app, &silence);
    app.until("the new silent gesture to finish", 10.0, |a| {
        (a.tree().by_id("ask.error")?.name()? == "Could not hear you: the clip is silent.")
            .then_some(())
    });
    assert_eq!(
        tempo(&app),
        Some(120.0),
        "speech after release reached the Producer"
    );

    app.drag_then(&app.by_id("ask.talk"), 0.0, 0.0, || {
        app.by_id("ask.listening");
        app.speak(&sound::sine(440.0, 1.0));
    });
    app.until("only the fresh Talk press submits speech", 20.0, |a| {
        (tempo(a) == Some(83.0)).then_some(())
    });
}

#[test]
#[ignore = "bills two Producer turns, a spoken line or two and a transcription: scripts/acceptance.sh --billed"]
fn billed_09_voice() {
    let app = App::start(billed(0.15));
    choose_voice(&app);

    // The app's own speech makes the spoken request.
    reset_meters(&app);
    let recording = app.start_recording();
    ask_next(
        &app,
        "Say this sentence aloud, word for word, and change nothing: Set the tempo to ninety seven.",
    );
    until_sounded_and_quiet(&app, "the Producer's sentence", 180.0);
    let sentence = app.stop_recording(recording);
    assert_eq!(
        tempo(&app),
        Some(120.0),
        "the Producer was to change nothing yet"
    );
    assert_real_model(&app);
    let spoken = sound::sounding(&sentence);
    assert!(spoken.len() > sound::RATE as usize / 2, "hardly a sentence");

    reset_meters(&app);
    let recording = app.start_recording();
    say(&app, spoken);
    app.until("the spoken tempo", 180.0, |a| {
        (tempo(a) == Some(97.0)).then_some(())
    });
    until_sounded_and_quiet(&app, "the Producer's answer", 180.0);
    let answer = app.stop_recording(recording);
    let peak = sound::peak(&answer);
    assert!(peak > 0.01, "the answer is silent (peak {peak})");
}
