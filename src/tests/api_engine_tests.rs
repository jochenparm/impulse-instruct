// ─── tests/api_engine_tests.rs ───────────────────────────────────────────────
// The plugin engine over HTTP: the plugin list, the state of instruments
// and inserts, their parameters and reloads.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::api_cmd_tests::call;
use super::engine_tests::{OCTAVE, SINE, delay_entry, fixtures, octave_entry, sine_entry};
use crate::api::EngineApi;
use crate::api::guard::Guard;
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor::Handle;
use crate::engine::registry::Registry;
use crate::engine::supervisor::{self, Config, SlotState};
use crate::model::TrackId;

async fn serve(handle: Handle, engine: EngineApi) -> std::net::SocketAddr {
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let router = crate::api::build_router(guard, handle, engine);
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

#[tokio::test]
async fn the_plugin_list_comes_from_the_registry() {
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let engine = EngineApi {
        registry: Registry::with(vec![
            octave_entry("/p/octave.clap".into()),
            sine_entry("/p/sine.clap".into()),
        ]),
        ..EngineApi::default()
    };
    let addr = serve(handle, engine).await;
    let (status, body) = call(addr, "GET", "/api/plugins", "").await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        json!([{
            "key": OCTAVE,
            "name": "KM Test Octave",
            "vendor": "",
            "version": "",
            "format": "clap",
            "instrument": false,
            "midi_effect": true,
            "editor": false,
            "path": "/p/octave.clap",
        }, {
            "key": SINE,
            "name": "KM Test Sine",
            "vendor": "",
            "version": "",
            "format": "clap",
            "instrument": true,
            "editor": false,
            "path": "/p/sine.clap",
        }])
    );
}

#[tokio::test]
async fn without_an_audio_device_instruments_are_unavailable() {
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let addr = serve(handle, EngineApi::default()).await;
    let (status, body) = call(addr, "GET", "/api/engine", "").await;
    assert_eq!(
        (status, body),
        (200, json!({ "audio": null, "strips": [] }))
    );
    for (method, path, body) in [
        (
            "POST",
            "/api/engine/editor",
            r#"{"track": 0, "open": true}"#,
        ),
        ("POST", "/api/engine/reload", r#"{"track": 0}"#),
        ("GET", "/api/engine/params?track=0", ""),
    ] {
        let (status, answer) = call(addr, method, path, body).await;
        assert_eq!(status, 503, "{path}: {answer}");
        assert_eq!(answer["error"], "no audio device plays");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_instrument_reports_its_state_and_parameters() {
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin.clone()), delay_entry(plugin)]);
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (plans, _plan_ports) = crate::engine::plan_rings();
    let config = Config {
        helper,
        sample_rate: 48_000,
        cpu: None,
        cores: Vec::new(),
    };
    let (supervisor, _) = supervisor::spawn(config, handle.clone(), registry.clone(), plans);
    let tx = Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some(SINE.into()),
            },
        ],
    };
    let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
    done.unwrap().unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while supervisor.status().first().map(|s| s.state) != Some(SlotState::Running) {
        assert!(Instant::now() < until, "{:?}", supervisor.status());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let engine = EngineApi {
        registry,
        supervisor: Some(supervisor),
        ..EngineApi::default()
    };
    let addr = serve(handle, engine).await;

    let (status, body) = call(addr, "GET", "/api/engine", "").await;
    assert_eq!(status, 200);
    assert_eq!(body["strips"][0]["state"], "running");
    assert_eq!(body["strips"][0]["plugin"], SINE);

    let (status, body) = call(addr, "GET", "/api/engine/params?track=0", "").await;
    assert_eq!(status, 200);
    let names: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, ["gain", "octave"]);

    let (status, body) = call(addr, "POST", "/api/engine/reload", r#"{"track": 0}"#).await;
    assert_eq!((status, &body["state"]), (200, &Value::from("running")));

    let (status, body) = call(addr, "GET", "/api/engine/params?track=5", "").await;
    assert_eq!(status, 409);
    assert_eq!(body["error"], "track 5 has no instrument");

    // An insert answers like an instrument.
    let add = r#"{"cmd": "add_insert", "strip": {"kind": "track", "track": 0},
                  "plugin": "clap:kapellmeister.test.delay"}"#;
    let (status, body) = call(addr, "POST", "/api/cmd", add).await;
    assert_eq!(status, 200, "{body}");
    let insert = body["created"][0]["insert"].as_u64().expect("an insert id");
    let slot = json!({ "kind": "insert", "insert": insert });
    let until = Instant::now() + Duration::from_secs(20);
    let entry = loop {
        let (_, body) = call(addr, "GET", "/api/engine", "").await;
        let strips = body["strips"].as_array().unwrap();
        let found = strips.iter().find(|s| s["slot"] == slot);
        if let Some(entry) = found.filter(|s| s["state"] == "running") {
            break entry.clone();
        }
        assert!(Instant::now() < until, "{body}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(entry["strip"], json!({ "kind": "track", "track": 0 }));
    assert_eq!(entry["latency"], 100);
    let params = format!("/api/engine/params?insert={insert}");
    let (status, body) = call(addr, "GET", &params, "").await;
    assert_eq!((status, &body[0]["name"]), (200, &Value::from("gain")));
    let reload = format!(r#"{{"insert": {insert}}}"#);
    let (status, body) = call(addr, "POST", "/api/engine/reload", &reload).await;
    assert_eq!((status, &body["slot"]), (200, &slot));
    let both = format!("/api/engine/params?track=0&insert={insert}");
    for path in [both.as_str(), "/api/engine/params"] {
        let (status, body) = call(addr, "GET", path, "").await;
        assert_eq!(status, 400, "{path}: {body}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bounce_writes_the_master_and_stems_with_the_live_sound() {
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (plans, _plan_ports) = crate::engine::plan_rings();
    let config = Config {
        helper: helper.clone(),
        sample_rate: 48_000,
        cpu: None,
        cores: Vec::new(),
    };
    let (supervisor, _) = supervisor::spawn(config, handle.clone(), registry.clone(), plans);
    let a4 = crate::command::NoteSpec {
        start: 0,
        len: 480,
        pitch: 69,
        vel: Some(127),
        prob: None,
        ratchet: None,
        cond: None,
    };
    let tx = Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead/1".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some(SINE.into()),
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: Some(1),
                notes: Some(vec![a4]),
                launch: Some(true),
            },
        ],
    };
    handle
        .submit(tx)
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while supervisor.status().first().map(|s| s.state) != Some(SlotState::Running) {
        assert!(Instant::now() < until, "{:?}", supervisor.status());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Live, the instrument plays at a quarter of full scale.
    let quarter = [0.25f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
    supervisor.set_state(TrackId(0), quarter).unwrap();
    let data_dir = std::env::temp_dir().join(format!("km-bounce-api-{}", std::process::id()));
    let engine = EngineApi {
        registry,
        supervisor: Some(supervisor),
        helper,
        data_dir: data_dir.clone(),
        ..EngineApi::default()
    };
    let addr = serve(handle, engine).await;

    for (body, why) in [
        (
            r#"{}"#,
            "nothing is arranged on the timeline: say where the bounce ends",
        ),
        (
            r#"{"to": 960, "stems": [{"track": 9}]}"#,
            "there is no track 9",
        ),
        (
            r#"{"to": 960, "stems": [{"track": 0, "bus": 1}]}"#,
            "a stem is a track or a bus",
        ),
    ] {
        let (status, answer) = call(addr, "POST", "/api/bounce", body).await;
        assert_eq!((status, &answer["error"]), (400, &Value::from(why)));
    }
    let (status, answer) = call(addr, "GET", "/api/bounce", "").await;
    assert_eq!((status, answer), (200, json!({ "state": "idle" })));

    let order = r#"{"name": "My song", "to": 960, "tail": 0, "stems": [{"track": 0}]}"#;
    let (status, answer) = call(addr, "POST", "/api/bounce", order).await;
    assert_eq!((status, &answer["state"]), (202, &Value::from("running")));
    let until = Instant::now() + Duration::from_secs(60);
    let done = loop {
        let (_, answer) = call(addr, "GET", "/api/bounce", "").await;
        if answer["state"] != "running" {
            break answer;
        }
        assert!(Instant::now() < until, "{answer}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(
        (done["seconds"].as_f64(), done["peak"].as_f64()),
        (Some(0.5), Some(0.25))
    );
    let folder = std::path::PathBuf::from(done["folder"].as_str().unwrap());
    assert!(folder.starts_with(data_dir.join("exports")), "{folder:?}");
    assert!(
        folder
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("My song-"),
        "{folder:?}"
    );
    let files: Vec<&str> = done["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    let names: Vec<String> = files
        .iter()
        .map(|f| {
            std::path::Path::new(f)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, ["master.wav", "track 0 Lead_1.wav"]);
    for file in &files {
        // A 44-byte header and half a second of stereo floats.
        let size = std::fs::metadata(file).unwrap().len();
        assert_eq!(size, 44 + 24_000 * 8, "{file}");
    }
    let _ = std::fs::remove_dir_all(&data_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_meters_show_every_strip_and_the_engine_line() {
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let addr = serve(handle.clone(), EngineApi::default()).await;
    let (status, body) = call(addr, "GET", "/api/meters", "").await;
    assert_eq!(
        (status, &body["error"]),
        (503, &Value::from("no audio device plays"))
    );

    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let (plans, _plan_ports) = crate::engine::plan_rings();
    let config = Config {
        helper,
        sample_rate: 48_000,
        cpu: None,
        cores: Vec::new(),
    };
    let (supervisor, _) = supervisor::spawn(config, handle.clone(), registry.clone(), plans);
    let tx = Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some(SINE.into()),
            },
        ],
    };
    handle
        .submit(tx)
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while supervisor.levels().len() < 2 {
        assert!(Instant::now() < until, "{:?}", supervisor.levels());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let engine = EngineApi {
        registry,
        supervisor: Some(supervisor),
        stats: Some(Default::default()),
        ..EngineApi::default()
    };
    let addr = serve(handle, engine).await;
    for (method, path) in [("GET", "/api/meters"), ("POST", "/api/meters/reset")] {
        let (status, body) = call(addr, method, path, "").await;
        assert_eq!(status, 200, "{path}: {body}");
        let strips: Vec<&Value> = body["strips"].as_array().unwrap().iter().collect();
        assert_eq!(strips[0]["strip"], json!({ "kind": "track", "track": 0 }));
        assert_eq!(strips[1]["strip"], json!({ "kind": "master" }));
        assert_eq!(strips[0]["level"], json!([0.0, 0.0]));
        assert_eq!(strips[1]["held"], json!([0.0, 0.0]));
        let line = &body["engine"];
        for field in [
            "load",
            "peak",
            "blocks",
            "late_blocks",
            "limiter_db",
            "realtime",
        ] {
            assert!(!line[field].is_null(), "{path}: no {field} in {line}");
        }
        assert!(
            line["helpers_without_realtime"].as_u64().unwrap() <= 1,
            "{line}"
        );
    }
}
