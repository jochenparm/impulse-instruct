// ─── tests/api_history_tests.rs ──────────────────────────────────────────────
// The history over HTTP and MCP: the tree, going to a step or a checkpoint,
// and the reasons a move is refused.

use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::{build_router, guard::Guard};
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor::{Handle, REPLACED};

const WAIT: Duration = Duration::from_secs(2);

fn app() -> (Router, Handle) {
    let (handle, _ports, _join) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    (
        build_router(guard, handle.clone(), Default::default()),
        handle,
    )
}

/// One request (a body unless `Null`), from `origin` if given.
async fn send(app: &Router, path: &str, body: Value, origin: Option<&str>) -> (StatusCode, Value) {
    let method = if body.is_null() { "GET" } else { "POST" };
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-11-25");
    if let Some(origin) = origin {
        req = req.header("origin", origin);
    }
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn goto(app: &Router, body: Value) -> (StatusCode, Value) {
    send(app, "/api/history/goto", body, None).await
}

fn tempo(handle: &Handle, bpm: f64) {
    let tx = Transaction {
        author: Author::Api,
        label: format!("tempo {bpm}"),
        at: At::Now,
        cmds: vec![Command::SetTempo { bpm }],
    };
    handle.submit(tx).recv_timeout(WAIT).unwrap().unwrap();
}

/// Three edits, two undone, and another edit: a second line from "tempo 90".
fn branch(handle: &Handle) {
    for bpm in [90.0, 100.0, 110.0] {
        tempo(handle, bpm);
    }
    for _ in 0..2 {
        handle.undo().recv_timeout(WAIT).unwrap().unwrap();
    }
    tempo(handle, 130.0);
}

/// A step's record in `GET /api/history`.
fn step<'a>(history: &'a Value, label: &str) -> &'a Value {
    history["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["label"] == label)
        .unwrap_or_else(|| panic!("no step {label}: {history}"))
}

fn id(history: &Value, label: &str) -> u64 {
    step(history, label)["id"].as_u64().unwrap()
}

#[tokio::test]
async fn the_tree_shows_a_branch_and_goes_to_a_step_or_a_checkpoint() {
    let (app, handle) = app();
    branch(&handle);
    let (status, history) = send(&app, "/api/history", Value::Null, None).await;
    assert_eq!(status, StatusCode::OK);
    let steps = history["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 5, "the root and four steps: {history}");
    assert!(steps[0]["parent"].is_null() && steps[0]["on_line"] == true);
    let fork = step(&history, "tempo 90");
    assert_eq!(
        (fork["branches"].clone(), fork["on_line"].clone()),
        (json!(1), json!(true))
    );
    assert_eq!(fork["last_child"], id(&history, "tempo 130"));
    assert_eq!(
        step(&history, "tempo 100")["parent"],
        id(&history, "tempo 90")
    );
    assert_eq!(step(&history, "tempo 110")["on_line"], false);
    assert_eq!(step(&history, "tempo 110")["has_snapshot"], true);
    assert_eq!(step(&history, "tempo 130")["author"]["kind"], "api");
    assert_eq!(history["current"], id(&history, "tempo 130"));
    assert_eq!(history["checkpoints"], json!({}));

    let other = id(&history, "tempo 110");
    let (status, moved) = goto(&app, json!({ "step": other })).await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved, json!({ "step": other, "label": "tempo 110" }));
    assert_eq!(handle.view().session.project.tempo.bpm, 110.0);
    assert_eq!(handle.view().current_step, other);

    let epoch = history["epoch"].as_u64().unwrap();
    let fast = id(&history, "tempo 130");
    handle
        .checkpoint_named(epoch, fast, "Fast".into())
        .recv_timeout(WAIT)
        .unwrap();
    let (_, history) = send(&app, "/api/history", Value::Null, None).await;
    assert_eq!(history["checkpoints"], json!({ "Fast": fast }));
    let (status, moved) = goto(&app, json!({ "checkpoint": "Fast", "epoch": epoch })).await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["label"], "tempo 130");
    assert_eq!(handle.view().session.project.tempo.bpm, 130.0);
}

#[tokio::test]
async fn a_move_that_cannot_happen_is_refused_with_the_reason() {
    let (app, handle) = app();
    branch(&handle);
    let view = handle.view();
    let (epoch, current) = (view.epoch(), view.current_step);
    let other = view.history_tree[1].id;
    let refusals = [
        (
            json!({ "step": 999 }),
            409,
            "step 999 is not in this project's history or is already current".to_string(),
        ),
        (
            json!({ "checkpoint": "Nope" }),
            409,
            "there is no checkpoint named \"Nope\"".into(),
        ),
        (
            json!({ "step": current }),
            409,
            format!("step {current} is not in this project's history or is already current"),
        ),
        (
            json!({ "step": other, "epoch": epoch + 1 }),
            409,
            REPLACED.into(),
        ),
        (
            json!({ "checkpoint": "Nope", "epoch": epoch + 1 }),
            409,
            REPLACED.into(),
        ),
        (json!({}), 400, "give either a step or a checkpoint".into()),
        (
            json!({ "step": other, "checkpoint": "Nope" }),
            400,
            "give either a step or a checkpoint".into(),
        ),
    ];
    for (body, code, why) in refusals {
        let (status, reply) = goto(&app, body.clone()).await;
        assert_eq!(
            (status.as_u16(), &reply["error"]),
            (code, &json!(why)),
            "{body}"
        );
    }
    let (status, _) = goto(&app, json!({ "step": "one" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        handle.view().session.project.rev,
        view.session.project.rev,
        "nothing moved"
    );
}

#[tokio::test]
async fn a_step_whose_state_was_evicted_is_refused_with_the_reason() {
    let (app, handle) = app();
    for n in 0..201 {
        tempo(&handle, 60.0 + f64::from(n) * 0.5);
    }
    // A branch at the oldest step stops the root from advancing, so a step
    // past the retention cap keeps its record without its state.
    let fork = handle.view().history[0].id;
    handle.go_to(fork).recv_timeout(WAIT).unwrap().unwrap();
    let evicted = (0..5)
        .find_map(|n| {
            tempo(&handle, 200.0 + f64::from(n));
            let view = handle.view();
            view.history_tree.iter().find(|s| !s.has_snapshot).cloned()
        })
        .expect("a step without its state");
    let (status, reply) = goto(&app, json!({ "step": evicted.id })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        reply["error"],
        format!(
            "History step {} needs its saved snapshot from the project folder.",
            evicted.id
        )
    );
}

#[tokio::test]
async fn the_guard_refuses_a_foreign_origin_on_both_routes() {
    let (app, handle) = app();
    branch(&handle);
    let before = handle.view();
    let evil = Some("https://unrelated.example");
    let (status, _) = send(&app, "/api/history", Value::Null, evil).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let body = json!({ "step": before.history_tree[1].id });
    let (status, _) = send(&app, "/api/history/goto", body, evil).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(handle.view().current_step, before.current_step);
}

async fn mcp(app: &Router, name: &str, args: Value) -> Value {
    let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}});
    send(app, "/mcp", request, None).await.1["result"].clone()
}

#[tokio::test]
async fn mcp_history_cannot_interrupt_a_take_even_if_the_snapshot_was_already_loading() {
    check_armed_history(false).await;
}

#[tokio::test]
async fn automation_arm_protects_history_while_stopped_even_during_a_cold_load() {
    check_armed_history(true).await;
}

async fn check_armed_history(automation: bool) {
    use super::journal_tests::tx_by;
    use crate::conductor::{UNDO_DEPTH, history::Snapshot};
    use crate::model::TrackId;
    use crate::projects::journal::JournalEvent;

    let (app, handle) = app();
    let (writer, events) = crossbeam_channel::unbounded();
    handle.attach_journal(writer);
    tempo(&handle, 91.0);
    let cold = handle.view();
    let track = Command::AddTrack {
        name: "Voice".into(),
        role: None,
    };
    handle
        .submit(tx_by(Author::User, "Voice", vec![track]))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    for i in 0..=UNDO_DEPTH {
        tempo(&handle, 100.0 + (i % 40) as f64);
    }
    handle.undo().recv_timeout(WAIT).unwrap().unwrap();
    let before = handle.view();
    let target = cold.current_step;
    let recording = handle.clone();
    let load = tokio::task::spawn_blocking(move || {
        loop {
            if let JournalEvent::LoadStep(id, done) = events.recv_timeout(WAIT).unwrap() {
                assert_eq!(id, target);
                let arm = if automation {
                    vec![Command::ArmAutomation {
                        armed: true,
                        punch_in: false,
                        punch_out: false,
                    }]
                } else {
                    vec![
                        Command::Record {
                            track: Some(TrackId(0)),
                        },
                        Command::Play,
                    ]
                };
                recording
                    .submit(tx_by(Author::User, "Record", arm))
                    .recv_timeout(WAIT)
                    .unwrap()
                    .unwrap();
                done(Ok(Snapshot::new(cold.session.project.clone(), vec![])));
                break;
            }
        }
    });
    let loaded = mcp(&app, "goto_step", json!({"step":target})).await;
    load.await.unwrap();
    assert_eq!(loaded["isError"], true, "{loaded}");
    for name in ["undo", "redo", "goto_step"] {
        let args = if name == "goto_step" {
            json!({"step":target})
        } else {
            json!({})
        };
        let result = mcp(&app, name, args).await;
        assert!(
            result["structuredContent"]["error"]
                .as_str()
                .unwrap()
                .contains("record"),
            "{result}"
        );
    }
    let view = handle.view();
    assert_eq!(view.current_step, before.current_step);
    assert_eq!(view.session.project.rev, before.session.project.rev);
    assert_eq!(
        view.session.perf.record,
        (!automation).then_some(TrackId(0))
    );
    assert_eq!(view.session.perf.playing, !automation);
    assert_eq!(view.session.perf.automation_arm.is_some(), automation);
    handle.undo().recv_timeout(WAIT).unwrap().unwrap();
}

#[tokio::test]
async fn an_editor_error_warns_after_the_move_in_http_and_mcp() {
    let (app, handle) = app();
    tempo(&handle, 91.0);
    let first = handle.view().current_step;
    tempo(&handle, 99.0);
    handle.after_cursor(Box::new(|_, _, done| done(Err("editor stopped".into()))));

    let (status, undone) = send(&app, "/api/undo", json!({}), None).await;
    assert_eq!(handle.view().current_step, first);
    assert_eq!(status, StatusCode::OK, "{undone}");
    assert_eq!(undone["label"], "tempo 99");
    assert!(
        undone["warning"]
            .as_str()
            .unwrap()
            .contains("editor stopped")
    );
    let redone = mcp(&app, "redo", json!({})).await;
    assert_ne!(redone["isError"], true, "{redone}");
    assert_eq!(redone["structuredContent"], undone);
    assert_eq!(handle.view().session.project.tempo.bpm, 99.0);

    let (status, moved) = goto(&app, json!({"step": first})).await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["label"], "tempo 91");
    assert_eq!(moved["step"], first);
    assert_eq!(moved["warning"], undone["warning"]);
    assert_eq!(
        goto(&app, json!({"step": first})).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn undo_and_redo_respect_the_project_and_never_treat_a_receipt_as_a_new_move() {
    let (app, handle) = app();
    let epoch = handle.view().epoch();
    let empty = send(&app, "/api/undo", json!({}), None).await;
    assert_eq!(
        empty,
        (StatusCode::CONFLICT, json!({"error":"nothing to undo"}))
    );
    tempo(&handle, 91.0);
    tempo(&handle, 99.0);
    let unknown = send(&app, "/api/undo", json!({"move_id":33}), None).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND, "{unknown:?}");
    let stale = mcp(&app, "undo", json!({"epoch":epoch+1})).await;
    assert_eq!(stale["structuredContent"]["error"], REPLACED, "{stale}");
    for malformed in [
        json!({"move":33}),
        json!({"move_id":null}),
        json!({"epoch":null}),
        json!([]),
    ] {
        let reply = send(&app, "/api/undo", malformed.clone(), None).await;
        assert_eq!(reply.0, StatusCode::BAD_REQUEST, "{malformed}: {reply:?}");
    }
    let unknown = send(&app, "/api/undo?move_id=33", json!({}), None).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND, "{unknown:?}");
    assert_eq!(handle.view().session.project.tempo.bpm, 99.0);

    let undone = mcp(&app, "undo", json!({"epoch":epoch})).await;
    assert_eq!(undone["structuredContent"]["label"], "tempo 99", "{undone}");
    assert_eq!(handle.view().session.project.tempo.bpm, 91.0);
    let redone = mcp(&app, "redo", json!({})).await;
    assert_eq!(redone["structuredContent"]["label"], "tempo 99", "{redone}");
    assert_eq!(handle.view().session.project.tempo.bpm, 99.0);
    let empty = mcp(&app, "redo", json!({})).await;
    assert_eq!(empty["isError"], true, "{empty}");
    assert_eq!(empty["structuredContent"]["error"], "nothing to redo");

    handle.set_closing(true).recv_timeout(WAIT).unwrap();
    let (status, refused) = send(&app, "/api/undo", json!({}), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused["error"], "The project is closing");
    assert_eq!(handle.view().session.project.tempo.bpm, 99.0);
}

#[tokio::test]
async fn mcp_reads_the_tree_and_goes_to_a_step_or_a_checkpoint() {
    let (app, handle) = app();
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}});
    assert_eq!(send(&app, "/mcp", init, None).await.0, StatusCode::OK);
    branch(&handle);
    let history = mcp(&app, "get_history", json!({})).await["structuredContent"].clone();
    assert_eq!(
        history,
        send(&app, "/api/history", Value::Null, None).await.1
    );
    let (epoch, other) = (
        history["epoch"].as_u64().unwrap(),
        id(&history, "tempo 100"),
    );

    let moved = mcp(&app, "goto_step", json!({ "step": other, "epoch": epoch })).await;
    assert_eq!(
        moved["structuredContent"],
        json!({ "step": other, "label": "tempo 100" })
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 100.0);

    let stale = mcp(
        &app,
        "goto_step",
        json!({ "step": id(&history, "tempo 130"), "epoch": epoch + 1 }),
    )
    .await;
    assert_eq!(stale["isError"], true);
    assert_eq!(stale["structuredContent"]["error"], REPLACED);
    let unknown = mcp(&app, "goto_step", json!({ "checkpoint": "Nope" })).await;
    assert_eq!(
        unknown["structuredContent"]["error"],
        "there is no checkpoint named \"Nope\""
    );

    handle
        .checkpoint_named(epoch, id(&history, "tempo 130"), "Fast".into())
        .recv_timeout(WAIT)
        .unwrap();
    let moved = mcp(&app, "goto_step", json!({ "checkpoint": "Fast" })).await;
    assert_eq!(moved["structuredContent"]["label"], "tempo 130", "{moved}");
    assert_eq!(handle.view().session.project.tempo.bpm, 130.0);
}
