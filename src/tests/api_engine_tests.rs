// ─── tests/api_engine_tests.rs ───────────────────────────────────────────────
// The plugin engine over HTTP: the plugin list, the instruments' state,
// their parameters and reloads.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::api_cmd_tests::call;
use super::engine_tests::{SINE, fixtures, sine_entry};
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
        registry: Registry::with(vec![sine_entry("/p/sine.clap".into())]),
        ..EngineApi::default()
    };
    let addr = serve(handle, engine).await;
    let (status, body) = call(addr, "GET", "/api/plugins", "").await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        json!([{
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
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (plans, _plan_ports) = crate::engine::plan_rings();
    let config = Config {
        helper,
        sample_rate: 48_000,
        cpu: None,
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
}
