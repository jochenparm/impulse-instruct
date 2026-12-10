// ─── tests/api_projects_tests.rs ─────────────────────────────────────────────
// Saving and opening projects by name over HTTP and MCP (src/api/projects.rs,
// src/api/mcp.rs): names only, and never throwing unsaved work away unasked.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::projects_tests::{add_track, conductor, home};
use crate::api::guard::Guard;
use crate::api::{EngineApi, build_router};
use crate::command::Author;
use crate::conductor::Handle;
use crate::projects::{Handle as Projects, UNSAVED};

fn app(test: &str) -> (Router, Handle) {
    let conductor = conductor();
    let engine = EngineApi {
        projects: Some(Projects::start(conductor.clone(), home(test))),
        ..Default::default()
    };
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    (build_router(guard, conductor.clone(), engine), conductor)
}

/// One request; the status and the JSON body (or the event-stream's data).
async fn send(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-11-25");
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = app.clone().oneshot(request.body(body).unwrap()).await;
    let response = response.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let value = serde_json::from_str(text).ok().or_else(|| {
        text.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .find_map(|data| serde_json::from_str(data.trim()).ok())
    });
    (status, value.unwrap_or(Value::Null))
}

#[tokio::test]
async fn projects_are_saved_and_opened_by_name_over_http() {
    let (app, conductor) = app("http");
    let (status, listed) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["projects"], json!([]));
    assert_eq!(listed["current"]["name"], Value::Null);

    add_track(&conductor, "Bass");
    let first = Some(json!({ "name": "First" }));
    let (status, saved) = send(&app, "POST", "/api/projects/save", first).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["name"], "First");
    // A name, never a path.
    let elsewhere = Some(json!({ "name": "../First" }));
    let (status, _) = send(&app, "POST", "/api/projects/save", elsewhere).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let path = Some(json!({ "path": "/tmp/First.kmproj" }));
    let (status, _) = send(&app, "POST", "/api/projects/save", path).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, new) = send(&app, "POST", "/api/projects/new", None).await;
    assert_eq!(status, StatusCode::OK, "{new}");
    add_track(&conductor, "Lead");
    let first = Some(json!({ "name": "First" }));
    let (status, refused) = send(&app, "POST", "/api/projects/open", first).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused["error"], UNSAVED);
    let discard = Some(json!({ "name": "First", "discard": true }));
    let (status, opened) = send(&app, "POST", "/api/projects/open", discard).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let (_, project) = send(&app, "GET", "/api/project", None).await;
    assert_eq!(project["epoch"], opened["rev"]);
    assert_eq!(project["project"]["tracks"][0]["name"], "Bass");
    let (_, listed) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(listed["projects"][0]["name"], "First");
    assert_eq!(listed["current"]["name"], "First");
}

#[tokio::test]
async fn mcp_saves_and_opens_by_name_and_keeps_unsaved_work() {
    let (app, conductor) = app("mcp");
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}});
    assert_eq!(
        send(&app, "POST", "/mcp", Some(init)).await.0,
        StatusCode::OK
    );
    let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    send(&app, "POST", "/mcp", Some(ready)).await;
    let mut id = 1;
    let mut call = async |name: &str, args: Value| {
        id += 1;
        let call = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":args}});
        send(&app, "POST", "/mcp", Some(call)).await.1["result"].clone()
    };

    add_track(&conductor, "Bass");
    let saved = call("save_project", json!({ "name": "Song" })).await;
    assert_eq!(saved["structuredContent"]["name"], "Song", "{saved}");
    add_track(&conductor, "Lead");
    for (tool, args) in [
        ("new_project", json!({})),
        ("open_project", json!({ "name": "Song" })),
    ] {
        let refused = call(tool, args).await;
        assert_eq!(refused["isError"], true, "{tool}: {refused}");
    }
    let saved = call("save_project", json!({})).await;
    assert_eq!(saved["structuredContent"]["name"], "Song", "{saved}");
    assert_ne!(call("new_project", json!({})).await["isError"], true);
    let opened = call("open_project", json!({ "name": "Song" })).await;
    let rev = &opened["structuredContent"]["rev"];
    assert_eq!(conductor.view().epoch(), rev.as_u64().unwrap(), "{opened}");
    assert_eq!(conductor.view().session.project.tracks.len(), 2);
    let listed = call("list_projects", json!({})).await;
    assert_eq!(listed["structuredContent"]["projects"][0]["name"], "Song");
}

#[tokio::test]
async fn without_a_projects_folder_the_routes_say_so() {
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    let app = build_router(guard, conductor(), EngineApi::default());
    let (status, body) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("not available"));
}

#[test]
fn a_save_asked_for_one_project_does_not_save_another_opened_meanwhile() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    // One blocking thread, held, so the save waits until B is open.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let conductor = conductor();
        let data = home("save-scope");
        let projects = Projects::start(conductor.clone(), data.clone());
        add_track(&conductor, "B track");
        projects.save_as("B", false).unwrap();
        projects.new_project(false, Author::User).unwrap();
        add_track(&conductor, "A track");
        projects.save_as("A", false).unwrap();
        let engine = EngineApi {
            projects: Some(projects.clone()),
            ..Default::default()
        };
        let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
        let app = build_router(guard, conductor.clone(), engine);
        let (ready, entered) = std::sync::mpsc::channel();
        let (release, held_until) = std::sync::mpsc::channel::<()>();
        let held = tokio::task::spawn_blocking(move || {
            ready.send(()).unwrap();
            held_until.recv().unwrap();
        });
        entered.recv().unwrap();
        let copy = Some(json!({ "name": "A copy" }));
        let mut save = Box::pin(send(&app, "POST", "/api/projects/save", copy));
        poll_fn(|cx| {
            assert!(save.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        projects.open("B", false, Author::User).unwrap();
        release.send(()).unwrap();
        held.await.unwrap();
        let (status, refused) = save.await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"], crate::conductor::REPLACED);
        assert!(!data.join("projects/A copy.kmproj").exists());
        assert_eq!(projects.status().name.as_deref(), Some("B"));
    });
}
