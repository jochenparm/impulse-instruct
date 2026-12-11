//! Step 9: talking to the Producer in the new window. A clip spoken while F9
//! is held is heard, carried out and answered aloud on the output; a silent
//! one is refused.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{
    ask_next, assert_real_model, billed, choose_voice, shows, tempo, until_sounded_and_quiet,
};
use crate::sound;

fn script() -> Value {
    json!({
        "producer": [
            { "calls": [["set_tempo", { "bpm": 97 }], ["say", { "text": "Ninety-seven it is." }]] },
            { "text": "The tempo is 97." },
        ],
        "heard": ["set the tempo to ninety seven"],
    })
}

/// Holds F9 while `samples` go into the microphone.
fn say(app: &App, samples: &[f32]) {
    let _talk = app.hold("F9");
    app.until("the microphone to listen", 5.0, |a| {
        (a.tree().by_id("ask.listening")?.name()? == "Listening").then_some(())
    });
    app.speak(samples);
}

fn reset_meters(app: &App) {
    let (status, body) = app.post("/api/meters/reset", json!({}));
    assert_eq!(status, 200, "{body}");
}

#[test]
#[ignore = "drives the next shell on a virtual display: scripts/acceptance.sh"]
fn ci_09_voice() {
    let app = App::start(Opts {
        ui: "next",
        script: Some(script()),
        ..Opts::default()
    });
    choose_voice(&app);

    say(&app, &vec![0.0; sound::RATE as usize]);
    // shortcut: only the log names a refused clip (the ask line and the
    // Producer's card do not), read it beside the line once that shows it.
    let log = app.by_id("log.open");
    app.click(&log);
    app.until("the silent clip refused", 10.0, |a| {
        shows(a, "Could not hear you: the clip is silent").then_some(())
    });
    app.click(&log);
    assert_eq!(tempo(&app), Some(120.0));

    reset_meters(&app);
    let recording = app.start_recording();
    say(&app, &sound::sine(330.0, 1.0));
    app.until("the spoken tempo", 20.0, |a| {
        (tempo(a) == Some(97.0)).then_some(())
    });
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
#[ignore = "bills two Producer turns, a spoken line or two and a transcription: scripts/acceptance.sh --billed"]
fn billed_09_voice() {
    let app = App::start(Opts {
        ui: "next",
        ..billed(0.15)
    });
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
