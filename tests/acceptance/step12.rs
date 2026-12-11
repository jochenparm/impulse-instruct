//! Step 12: "Export WAV" with a track's stem writes the master and the stem
//! as files that play A4.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::app::{App, Opts};
use crate::sound;
use crate::step02::{add_track, load_instrument};

/// The left channel of a 32-bit float stereo WAV file as the export writes
/// them, and its sample rate.
fn left_channel(path: &Path) -> (Vec<f32>, u32) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let rate = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    assert!(
        &bytes[..4] == b"RIFF" && &bytes[8..16] == b"WAVEfmt " && &bytes[36..40] == b"data",
        "{} is not a plain WAV file",
        path.display()
    );
    assert_eq!(
        (u16_at(20), u16_at(22), u16_at(34)),
        (3, 2, 32),
        "{} is not 32-bit float stereo",
        path.display()
    );
    let frames = bytes[44..].as_chunks::<8>().0;
    let left = frames
        .iter()
        .map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]]))
        .collect();
    (left, rate)
}

/// One bar of A4 on the timeline, exported from the window with the first
/// track's stem: two files, each playing A4.
fn export_plays_a4(app: &App) {
    let a4 = json!({"cmd": "add_clip", "track": 0, "bars": 1,
                    "notes": [{"start": 0, "len": 3840, "pitch": 69, "vel": 100}]});
    let (status, body) = app.post("/api/cmd", a4);
    assert_eq!(status, 200, "{body}");
    let clip = body["created"][0]["clip"].as_u64().expect("the clip's id");
    let place = json!({"cmd": "place_clip", "clip": clip, "start": 0, "len": 3840});
    let (status, body) = app.post("/api/cmd", place);
    assert_eq!(status, 200, "{body}");

    app.click(&app.by_id("browser.search"));
    app.type_text("Audio export");
    app.key("Escape");
    let audio_export = app.by_id("browser.files.audio");
    assert_eq!(audio_export.name(), Some("Audio export"));
    app.click(&audio_export);
    app.click(&app.by_id("bounce"));
    let stems = app.by_id("bounce.stems");
    assert_eq!(stems.name(), Some("Stems (0)"));
    app.click(&stems);
    let track = app.by_id("bounce.track.0");
    assert_eq!(track.name(), Some("Track · Track 1"));
    app.click(&track);
    if app.tree().by_id("bounce.track.0").is_some() {
        app.key("Escape");
    }
    app.until("one stem selected", 5.0, |a| {
        (a.tree().by_id("bounce.stems")?.name()? == "Stems (1)").then_some(())
    });
    app.click(&app.by_id("bounce.start"));
    let done = app.until("the export", 60.0, |a| {
        let (_, status) = a.get("/api/bounce");
        match status["state"].as_str()? {
            "done" => Some(status),
            "failed" => panic!("the export failed: {status}"),
            _ => None,
        }
    });
    app.until("the window to report the export", 10.0, |a| {
        let tree = a.tree();
        tree.by_id("bounce.result")?
            .name()?
            .starts_with("Exported 2 WAV files")
            .then_some(())
    });
    app.shot("exported");

    let files: Vec<PathBuf> = done["files"]
        .as_array()
        .expect("the exported files")
        .iter()
        .filter_map(|f| f.as_str().map(PathBuf::from))
        .collect();
    assert_eq!(files.len(), 2, "the master and one stem: {done}");
    for file in &files {
        let (left, rate) = left_channel(file);
        // Half a second into the bar, for a second: the note sounds.
        let middle = &left[rate as usize / 2..rate as usize * 3 / 2];
        let peak = sound::peak(middle);
        assert!(peak > 0.01, "{} is silent (peak {peak})", file.display());
        let hz = sound::pitch_hz(middle, rate).expect("a pitch in the export");
        assert!(
            (hz - 440.0).abs() < 4.4,
            "{} plays {hz} Hz, not A4",
            file.display()
        );
    }
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_12_export() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    add_track(&app);
    load_instrument(&app, "KM Test Sine");
    export_plays_a4(&app);
}

#[test]
#[ignore = "needs Surge XT in ~/.clap: scripts/acceptance.sh"]
fn local_12_export_surge() {
    let home = std::env::var_os("HOME").expect("HOME");
    let surge = PathBuf::from(home).join(".clap/Surge XT.clap");
    assert!(surge.exists(), "{} is missing", surge.display());
    let app = App::start(Opts {
        ui: "next",
        plugins: vec![surge],
        ..Opts::default()
    });
    add_track(&app);
    load_instrument(&app, "Surge XT");
    export_plays_a4(&app);
}
