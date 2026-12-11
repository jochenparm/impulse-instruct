// ─── tests/api_cmd_tests.rs ──────────────────────────────────────────────────
// Commands over HTTP reach the conductor as the API's transactions.

use serde_json::Value;

use crate::api::guard::Guard;
use crate::command::Session;

async fn serve() -> std::net::SocketAddr {
    serve_with(Default::default()).await
}

async fn serve_with(engine: crate::api::EngineApi) -> std::net::SocketAddr {
    let (handle, _clock, _thread) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, crate::api::build_router(guard, handle, engine))
            .await
            .unwrap();
    });
    addr
}

/// One HTTP/1.1 request; the status code and the JSON body.
pub(super) async fn call(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        addr.port(),
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let json = response
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn commands_apply_and_report_what_they_created() {
    let addr = serve().await;
    let (status, body) = call(
        addr,
        "POST",
        "/api/cmd",
        r#"{"cmd": "add_track", "name": "Bass", "role": "bass"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["rev"], 1);
    assert_eq!(body["created"][0]["track"], 0);

    let tx = r#"{"label": "Groove", "cmds": [
        {"cmd": "add_clip", "track": 0, "bars": 2, "launch": true,
         "notes": [{"start": 0, "len": 240, "pitch": 36}]},
        {"cmd": "set_tempo", "bpm": 128}
    ]}"#;
    let (status, body) = call(addr, "POST", "/api/cmd", tx).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["created"][0]["clip"], 1);

    let (status, project) = call(addr, "GET", "/api/project", "").await;
    assert_eq!(status, 200);
    assert_eq!(project["project"]["tempo"]["bpm"], 128.0);
    assert_eq!(
        project["project"]["tracks"][0]["clips"][0]["notes"][0]["pitch"],
        36
    );
    assert_eq!(project["performance"]["active"]["0"]["clip"], 1);
    assert_eq!(project["undo"], "Groove");

    let (_, log) = call(addr, "GET", "/api/log?since=1", "").await;
    assert_eq!(log[0]["label"], "Groove");
    assert_eq!(log[0]["author"]["kind"], "api");
}

#[tokio::test]
async fn a_refusal_is_a_conflict_with_the_reason() {
    let addr = serve().await;
    let (status, body) = call(
        addr,
        "POST",
        "/api/cmd",
        r#"{"cmd": "remove_clip", "clip": 9}"#,
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(body["error"], "there is no clip 9");
    let (status, _) = call(addr, "POST", "/api/cmd", r#"{"cmd": "nonsense"}"#).await;
    assert_eq!(status, 422);
}

#[tokio::test]
async fn a_transaction_for_another_project_is_refused() {
    let addr = serve().await;
    let (_, project) = call(addr, "GET", "/api/project", "").await;
    let epoch = project["epoch"].as_u64().unwrap();
    let tx =
        |epoch| format!(r#"{{"epoch": {epoch}, "cmds": [{{"cmd": "set_tempo", "bpm": 99}}]}}"#);
    let (status, body) = call(addr, "POST", "/api/cmd", &tx(epoch + 1)).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"], crate::conductor::REPLACED);
    let (status, body) = call(addr, "POST", "/api/cmd", &tx(epoch)).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn undo_and_redo_answer_with_the_label() {
    let addr = serve().await;
    let (status, _) = call(addr, "POST", "/api/undo", "").await;
    assert_eq!(status, 409, "nothing to undo yet");
    call(
        addr,
        "POST",
        "/api/cmd",
        r#"{"cmd": "set_swing", "swing": 0.3}"#,
    )
    .await;
    let (status, body) = call(addr, "POST", "/api/undo", "").await;
    assert_eq!(
        (status, body["label"].as_str()),
        (200, Some("set the swing to 0.30"))
    );
    let (status, _) = call(addr, "POST", "/api/redo", "").await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn studio_routes_are_replaced_whole_and_checked_and_routes_report_their_state() {
    let addr = serve().await;
    let (status, body) = call(addr, "GET", "/api/midi/routes", "").await;
    assert_eq!(status, 200);
    assert_eq!(body["client"], Value::Null, "no MIDI thread here");
    assert_eq!(body["routes"], serde_json::json!([]));

    let studio = r#"{"routes": [
        {"from": {"kind": "port", "name": "Keystation"}, "to": {"kind": "virtual", "name": "Keys"}},
        {"from": {"kind": "virtual", "name": "Keys"}, "to": {"kind": "port", "name": "20:0"},
         "rules": [{"when": {"kinds": ["note"]}, "then": [{"action": "transpose", "semitones": -12}]}],
         "enabled": false}]}"#;
    let (status, body) = call(addr, "PUT", "/api/midi/studio", studio).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["routes"][1]["id"], 1);
    assert_eq!(
        body["routes"][0]["enabled"], true,
        "on unless said otherwise"
    );
    let (_, stored) = call(addr, "GET", "/api/midi/studio", "").await;
    assert_eq!(stored, body);

    let looped = r#"{"routes": [{"from": {"kind": "virtual", "name": "Keys"},
                                 "to": {"kind": "virtual", "name": "Keys"}}]}"#;
    let (status, body) = call(addr, "PUT", "/api/midi/studio", looped).await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().contains("to itself"),
        "{body}"
    );
    let (_, stored) = call(addr, "GET", "/api/midi/studio", "").await;
    assert_eq!(stored["routes"].as_array().unwrap().len(), 2, "unchanged");
}

#[tokio::test]
async fn inject_and_panic_need_the_midi_thread_and_checked_messages() {
    let addr = serve().await;
    let note = r#"{"type": "note_on", "channel": 0, "key": 60, "velocity": 100}"#;
    let to = r#"{"kind": "port", "name": "Synth"}"#;
    let body = format!(r#"{{"to": {to}, "messages": [{note}]}}"#);
    let (status, answer) = call(addr, "POST", "/api/midi/inject", &body).await;
    assert_eq!(status, 503, "{answer}");
    assert_eq!(answer["error"], "MIDI is not running: no ALSA sequencer");
    let (status, _) = call(addr, "POST", "/api/midi/panic", "").await;
    assert_eq!(status, 503);

    let both = format!(r#"{{"to": {to}, "from": {to}, "messages": [{note}]}}"#);
    let (status, answer) = call(addr, "POST", "/api/midi/inject", &both).await;
    assert_eq!(status, 400, "{answer}");
    let channel_16 = r#"{"type": "note_on", "channel": 16, "key": 60, "velocity": 100}"#;
    let bad = format!(r#"{{"to": {to}, "messages": [{channel_16}]}}"#);
    let (status, answer) = call(addr, "POST", "/api/midi/inject", &bad).await;
    assert_eq!(status, 400);
    assert!(
        answer["error"].as_str().unwrap().contains("channel 16"),
        "{answer}"
    );
}

#[tokio::test]
async fn the_ui_tree_is_served_only_with_ui_test() {
    let addr = serve().await;
    let (status, _) = call(addr, "GET", "/api/ui/tree", "").await;
    assert_eq!(status, 404, "no --ui-test, no route");

    let latest = crate::ui::probe::Latest::default();
    let addr = serve_with(crate::api::EngineApi {
        ui_tree: Some(latest.clone()),
        ..Default::default()
    })
    .await;
    let (status, _) = call(addr, "GET", "/api/ui/tree", "").await;
    assert_eq!(status, 503, "no frame yet");
    *latest.lock().unwrap() = Some(std::sync::Arc::new(crate::ui::probe::Snapshot {
        frame: 7,
        ..Default::default()
    }));
    let (status, tree) = call(addr, "GET", "/api/ui/tree", "").await;
    assert_eq!(status, 200);
    assert_eq!(tree["frame"], 7);
}
