// ─── tests/api_cmd_tests.rs ──────────────────────────────────────────────────
// Commands over HTTP reach the conductor as the API's transactions.

use serde_json::Value;

use crate::api::guard::Guard;
use crate::command::Session;

async fn serve() -> std::net::SocketAddr {
    let (handle, _clock, _thread) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            crate::api::build_router(guard, handle, Default::default()),
        )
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
