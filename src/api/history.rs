//! History over HTTP and MCP: the tree of steps, and going to a step by id
//! or by checkpoint name.  A move is bound to the project it was asked for
//! and refused with the reason; agents have no route here.

use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::conductor::{Handle, REPLACED, View};

/// A move is instant; this only bounds a conductor that stopped answering.
const WAIT: Duration = Duration::from_secs(5);

/// Where to go: a step id or a checkpoint name, in the project of `epoch`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GoTo {
    step: Option<u64>,
    checkpoint: Option<String>,
    epoch: Option<u64>,
}

/// Every retained step (the root included), the current one and the checkpoints.
pub(super) fn tree(view: &View) -> Value {
    let steps: Vec<Value> = view
        .history_tree
        .iter()
        .map(|s| {
            json!({
                "id": s.id, "parent": s.parent, "author": s.author, "label": s.label,
                "rev": s.rev, "on_line": s.on_line, "branches": s.branches,
                "last_child": s.last_child, "has_snapshot": s.has_snapshot,
            })
        })
        .collect();
    json!({
        "epoch": view.epoch(),
        "current": view.current_step,
        "checkpoints": *view.checkpoints,
        "steps": steps,
    })
}

/// Why going to `step` in the project of `epoch` moved nothing, read from
/// the view after the refusal.
fn why_not(view: &View, epoch: u64, step: u64) -> String {
    if view.epoch() != epoch {
        return REPLACED.into();
    }
    match view.history_tree.iter().find(|s| s.id == step) {
        None => format!("there is no step {step} in this project's history"),
        Some(_) if view.current_step == step => format!("step {step} is the current one"),
        Some(s) if !s.has_snapshot => {
            format!("step {step} ({}) is no longer kept in memory", s.label)
        }
        Some(_) => "nothing moved: the app is closing".into(),
    }
}

/// Go to a step or checkpoint: `{"step", "label"}` of the step now current,
/// or the refusal (409; 400 for a body that names no single target).
pub(super) async fn go_to(handle: &Handle, body: GoTo) -> Result<Value, (StatusCode, String)> {
    let view = handle.view();
    let epoch = body.epoch.unwrap_or_else(|| view.epoch());
    if epoch != view.epoch() {
        return Err((StatusCode::CONFLICT, REPLACED.into()));
    }
    let step = match (body.step, body.checkpoint) {
        (Some(step), None) => step,
        (None, Some(name)) => *view.checkpoints.get(&name).ok_or_else(|| {
            let why = format!("there is no checkpoint named \"{name}\"");
            (StatusCode::CONFLICT, why)
        })?,
        _ => {
            let why = "give either a step or a checkpoint";
            return Err((StatusCode::BAD_REQUEST, why.into()));
        }
    };
    // SWITCH to `move_history(CursorAction::GoTo(step))` once #169 has it, and answer its Err(reason) as given.
    let outcome = handle.in_epoch(epoch).go_to(step);
    let moved = tokio::task::spawn_blocking(move || outcome.recv_timeout(WAIT))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    match moved {
        Some(reply) => {
            let label = view.history_tree.iter().find(|s| s.id == step);
            Ok(json!({ "step": step, "label": label.map_or(reply, |s| s.label.clone()) }))
        }
        None => Err((StatusCode::CONFLICT, why_not(&handle.view(), epoch, step))),
    }
}

async fn get_history(State(handle): State<Handle>) -> Response {
    Json(tree(&handle.view())).into_response()
}

async fn post_goto(State(handle): State<Handle>, body: axum::body::Bytes) -> Response {
    let outcome = match serde_json::from_slice(&body) {
        Ok(body) => go_to(&handle, body).await,
        Err(e) => Err((StatusCode::BAD_REQUEST, e.to_string())),
    };
    match outcome {
        Ok(done) => Json(done).into_response(),
        Err((code, why)) => (code, Json(json!({ "error": why }))).into_response(),
    }
}

/// The history routes, for the guarded router.
pub fn routes() -> Router<Handle> {
    Router::new()
        .route("/api/history", get(get_history))
        .route("/api/history/goto", post(post_goto))
}
