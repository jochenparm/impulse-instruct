//! The piano roll edits the selected note, and the window's locks protect it
//! and its instrument from other writers.

use super::{assign_scene_cell, command};
use crate::app::{App, Opts, SINE};
use serde_json::{Value, json};

fn track_and_clip(app: &App) -> (u64, u64) {
    let track = command(app, json!({"cmd":"add_track","name":"Lead"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    let clip = command(
        app,
        json!({
            "cmd":"add_clip","track":track,"name":"Riff","bars":1,
            "notes":[{"start":0,"len":480,"pitch":60,"vel":96}]
        }),
    )["created"][0]["clip"]
        .as_u64()
        .unwrap();
    (track, clip)
}

fn project(app: &App) -> Value {
    let (status, mut body) = app.get("/api/project");
    assert_eq!(status, 200, "{body}");
    body["project"].take()
}

fn set_field(app: &App, label: &str, value: &str) {
    let field = app.right_of(label);
    assert_eq!(field.role, "SpinButton", "{label}");
    app.click(&field);
    app.key("ctrl+a");
    app.type_text(value);
    app.key("Return");
}

#[test]
#[ignore = "runs the real window on the acceptance display"]
fn ci_03_edit_an_off_grid_note_in_the_piano_roll() {
    let app = App::start(Opts::default());
    track_and_clip(&app);
    let note = project(&app)["tracks"][0]["clips"][0]["notes"][0].clone();
    let note_label = format!("Note {}", note["id"]);
    app.click(&app.find("1/16"));
    app.click(&app.find("Off"));
    let painted = app.find(&note_label);
    // One fifth of a 480-tick note falls between the available grid divisions.
    let [left, _, right, _] = painted.bounds.unwrap();
    app.drag(&painted, (right - left) / 5.0, 0.0);
    let moved = app.until("note moved off grid", 5.0, |app| {
        let start = project(app)["tracks"][0]["clips"][0]["notes"][0]["start"]
            .as_u64()
            .unwrap();
        (start.abs_diff(96) <= 5).then_some(start)
    });
    let mut expected_note = note;
    expected_note["start"] = json!(moved);
    for (label, input, property, expected) in [
        ("Length", "317", "/len", json!(317)),
        ("Velocity", "77", "/vel", json!(77)),
        ("Probability %", "50", "/prob", json!(0.5)),
        ("Ratchet", "3", "/ratchet", json!(3)),
        ("of", "4", "/cond/b", json!(4)),
        ("Plays on pass", "2", "/cond/a", json!(2)),
    ] {
        *expected_note.pointer_mut(property).unwrap() = expected;
        set_field(&app, label, input);
        app.until(label, 5.0, |app| {
            let project = project(app);
            (project["tracks"][0]["clips"][0]["notes"]
                .as_array()
                .unwrap()
                == std::slice::from_ref(&expected_note))
            .then_some(())
        });
    }
    app.shot("piano-roll-note-properties");
}

fn assert_locked(app: &App, lock: Value, command: Value, reason: &str) {
    app.until("lock in the project", 5.0, |app| {
        project(app)["locks"]
            .as_array()
            .unwrap()
            .contains(&lock)
            .then_some(())
    });
    let before = project(app);
    let (status, body) = app.post("/api/cmd", command);
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], reason);
    let after = project(app);
    assert_eq!(after["rev"], before["rev"]);
    assert_eq!(after, before);
}

#[test]
#[ignore = "runs the real window and test instrument on the acceptance display"]
fn ci_04_knob_clip_and_track_locks_refuse_api_edits() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let (track, clip) = track_and_clip(&app);
    command(
        &app,
        json!({"cmd":"set_instrument","track":track,"plugin":SINE}),
    );
    let cell = assign_scene_cell(&app, track, clip);
    let header = format!("track.{track}.select");
    app.click(&app.by_id(&header));
    let gain = app.by_id(&format!("device.{track}.param.1"));
    assert_eq!(gain.name(), Some("gain"));
    app.click_with(&gain, "ctrl");
    assert_locked(
        &app,
        json!({"kind":"param","id":{"track":track,"id":1}}),
        json!({"cmd":"set_param","track":track,"plugin":SINE,"id":1,"value":0.25}),
        &format!("parameter 1 on track {track} is locked"),
    );
    // Lock the clip first: a parent track lock would mask a broken clip lock.
    app.right_click(&app.by_id(&cell));
    app.click(&app.by_id(&format!("clip.{clip}.lock")));
    assert_locked(
        &app,
        json!({"kind":"clip","id":clip}),
        json!({"cmd":"write_notes","clip":clip,"notes":[]}),
        &format!("clip {clip} is locked: only the user may change it"),
    );
    app.right_click(&app.by_id(&header));
    app.click(&app.by_id(&format!("track.{track}.lock")));
    assert_locked(
        &app,
        json!({"kind":"track","id":track}),
        json!({"cmd":"set_mix","track":track,"pan":0.7}),
        &format!("track {track} is locked: only the user may change it"),
    );
}
