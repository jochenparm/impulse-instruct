//! Commands over HTTP: the same transactions the window and the agents
//! send, with the author "API".

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::command::digest::describe;
use crate::command::{At, Author, Command, Transaction};
use crate::conductor::Handle;

/// How long a request waits for its transaction (a bar line at 20 BPM in
/// 32/4 is under 100 s; anything slower is answered as pending).
const WAIT: Duration = Duration::from_secs(30);

/// Either one command, or a transaction of several.
#[derive(Deserialize)]
#[serde(untagged)]
enum CmdBody {
    Tx {
        cmds: Vec<Command>,
        label: Option<String>,
        at: Option<At>,
        /// The `epoch` of `GET /api/project` the commands were written for:
        /// refused once another project is open.
        epoch: Option<u64>,
    },
    One(Command),
}

fn refused(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

async fn post_cmd(State(handle): State<Handle>, Json(body): Json<CmdBody>) -> Response {
    let (cmds, label, at, epoch) = match body {
        CmdBody::Tx {
            cmds,
            label,
            at,
            epoch,
        } => (cmds, label, at.unwrap_or_default(), epoch),
        CmdBody::One(cmd) => (vec![cmd], None, At::Now, None),
    };
    reply(dispatch(&handle, Author::Api, cmds, label, at, epoch).await)
}

#[derive(Deserialize)]
struct ApplyOptions {
    label: Option<String>,
    #[serde(default)]
    at: At,
}

async fn post_named(
    State(handle): State<Handle>,
    Path(name): Path<String>,
    Query(opts): Query<ApplyOptions>,
    body: Option<Json<Map<String, Value>>>,
) -> Response {
    match crate::command::catalog::from_named(&name, body.map(|b| b.0).unwrap_or_default()) {
        Ok(cmd) => {
            reply(dispatch(&handle, Author::Api, vec![cmd], opts.label, opts.at, None).await)
        }
        Err(e) => refused(StatusCode::BAD_REQUEST, e),
    }
}

fn reply(result: Result<Value, (StatusCode, String)>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err((code, message)) => refused(code, message),
    }
}

/// `epoch`: the project the commands were written for, if the caller says.
pub(super) async fn dispatch(
    handle: &Handle,
    author: Author,
    cmds: Vec<Command>,
    label: Option<String>,
    at: At,
    epoch: Option<u64>,
) -> Result<Value, (StatusCode, String)> {
    let Some(first) = cmds.first() else {
        return Err((StatusCode::BAD_REQUEST, "no commands".into()));
    };
    let label = label.unwrap_or_else(|| {
        let what = describe(first, &handle.view().session.project);
        match cmds.len() {
            1 => what,
            n => format!("{what} (+{} more)", n - 1),
        }
    });
    let tx = Transaction {
        author,
        label,
        at,
        cmds,
    };
    let outcome = match epoch {
        Some(epoch) => handle.submit_in(epoch, tx),
        None => handle.submit(tx),
    };
    let waited = tokio::task::spawn_blocking(move || outcome.recv_timeout(WAIT)).await;
    match waited {
        Ok(Ok(Ok(done))) => Ok(json!({ "rev": done.rev, "created": done.created })),
        Ok(Ok(Err(refusal))) => Err((StatusCode::CONFLICT, refusal.to_string())),
        Ok(Err(crossbeam_channel::RecvTimeoutError::Timeout)) => {
            Err((StatusCode::ACCEPTED, "pending: not applied yet".into()))
        }
        _ => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "conductor unavailable".into(),
        )),
    }
}

#[derive(Serialize)]
struct ProjectBody<'a> {
    epoch: u64,
    project: &'a crate::model::Project,
    performance: &'a crate::model::Performance,
    undo: Option<&'a str>,
    redo: Option<&'a str>,
}

async fn get_project(State(handle): State<Handle>) -> Response {
    let view = handle.view();
    Json(ProjectBody {
        epoch: view.epoch(),
        project: &view.session.project,
        performance: &view.session.perf,
        undo: view.undo.as_deref(),
        redo: view.redo.as_deref(),
    })
    .into_response()
}

#[derive(Deserialize)]
struct Since {
    since: Option<u64>,
}

async fn get_log(State(handle): State<Handle>, Query(q): Query<Since>) -> Response {
    let view = handle.view();
    let since = q.since.unwrap_or(0);
    let entries: Vec<_> = view.log.iter().filter(|e| e.rev > since).collect();
    Json(entries).into_response()
}

async fn undo_redo(handle: Handle, redo: bool) -> Response {
    use crate::conductor::CursorAction;
    let outcome = handle.move_history(if redo {
        CursorAction::Redo
    } else {
        CursorAction::Undo
    });
    let waited = tokio::task::spawn_blocking(move || outcome.recv_timeout(WAIT)).await;
    match waited {
        Ok(Ok(Ok(Some(label)))) => Json(json!({ "label": label })).into_response(),
        Ok(Ok(Err(why))) => refused(StatusCode::CONFLICT, why),
        _ => refused(
            StatusCode::CONFLICT,
            if redo {
                "nothing to redo"
            } else {
                "nothing to undo"
            },
        ),
    }
}

async fn post_undo(State(handle): State<Handle>) -> Response {
    undo_redo(handle, false).await
}

async fn post_redo(State(handle): State<Handle>) -> Response {
    undo_redo(handle, true).await
}

async fn get_midi_ports() -> Response {
    match tokio::task::spawn_blocking(|| crate::midi::io::scan(None)).await {
        Ok(Ok(ports)) => {
            let names: Vec<String> = ports.into_iter().map(|p| p.name).collect();
            Json(names).into_response()
        }
        Ok(Err(e)) => refused(StatusCode::SERVICE_UNAVAILABLE, e),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn import_midi(state: State<Handle>, bytes: axum::body::Bytes) -> Response {
    let command = Command::ImportMidi {
        data: STANDARD.encode(bytes),
    };
    post_cmd(state, Json(CmdBody::One(command))).await
}

async fn export_midi(State(handle): State<Handle>) -> Response {
    let view = handle.view();
    match tokio::task::spawn_blocking(move || crate::midi::file::export(&view.session.project))
        .await
    {
        Ok(Ok(bytes)) => {
            ([(axum::http::header::CONTENT_TYPE, "audio/midi")], bytes).into_response()
        }
        Ok(Err(reason)) => refused(StatusCode::UNPROCESSABLE_ENTITY, reason),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The command routes, for the guarded router.
pub fn routes() -> Router<Handle> {
    Router::new()
        .route("/api/cmd", post(post_cmd))
        .route("/api/cmd/{name}", post(post_named))
        .route("/api/project", get(get_project))
        .route("/api/log", get(get_log))
        .route("/api/undo", post(post_undo))
        .route("/api/redo", post(post_redo))
        .route("/api/midi/ports", get(get_midi_ports))
        .route("/api/midi/import", post(import_midi))
        .route("/api/midi/export", get(export_midi))
}
