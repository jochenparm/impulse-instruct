//! History over HTTP and MCP: the tree of steps, and going to a step by id
//! or by checkpoint name.  A move is bound to the project it was asked for
//! and refused with the reason; agents have no route here.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::conductor::{CursorAction, Handle, HistoryOutcome, REPLACED, View};

// An old snapshot may queue behind project writes. Its receipt survives this HTTP deadline.
pub(super) const WAIT: Duration = Duration::from_secs(60);
type Answer = Result<Value, (StatusCode, String)>;

struct Move {
    epoch: u64,
    step: u64,
    label: Option<String>,
    result: tokio::sync::watch::Receiver<Option<HistoryOutcome>>,
}

impl Move {
    fn answer(&self) -> Option<Answer> {
        let closed = self.result.has_changed().is_err();
        let result = self.result.borrow();
        match result.as_ref() {
            Some(Ok(Some(reply))) => Some(Ok(json!({
                "step": self.step, "label": self.label.as_ref().unwrap_or(reply)
            }))),
            Some(Ok(None)) => Some(Err((
                StatusCode::CONFLICT,
                format!(
                    "step {} is not in this project's history or is already current",
                    self.step
                ),
            ))),
            Some(Err(why)) => Some(Err((StatusCode::CONFLICT, why.clone()))),
            None if closed => Some(Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "conductor unavailable".into(),
            ))),
            None => None,
        }
    }

    fn pending(&self, id: u64) -> Value {
        json!({"status":"pending","move_id":id,"epoch":self.epoch,"step":self.step})
    }
}

#[derive(Default)]
struct Receipts {
    last: u64,
    moves: BTreeMap<u64, Move>,
}

#[derive(Clone, Default)]
pub(super) struct Moves(Arc<Mutex<Receipts>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoryQuery {
    move_id: Option<u64>,
}

impl Moves {
    fn remember(&self, request: Move) -> Value {
        let mut receipts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        receipts.last += 1;
        let id = receipts.last;
        // Keep every outstanding request and the most recent 256 receipts.
        let cutoff = id.saturating_sub(256);
        receipts
            .moves
            .retain(|number, m| *number > cutoff || m.answer().is_none());
        let pending = request.pending(id);
        receipts.moves.insert(id, request);
        pending
    }

    pub(super) fn read(&self, handle: &Handle, query: HistoryQuery) -> Answer {
        let Some(id) = query.move_id else {
            return Ok(tree(&handle.view()));
        };
        let receipts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let m = receipts.moves.get(&id).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("no history move receipt {id}"),
            )
        })?;
        match m.answer() {
            Some(Ok(done)) => Ok(
                json!({"status":"completed","move_id":id,"epoch":m.epoch,"step":m.step,"label":done["label"]}),
            ),
            Some(Err((code, why))) => {
                let status = if code == StatusCode::CONFLICT {
                    "refused"
                } else {
                    "unavailable"
                };
                Ok(json!({"status":status,"move_id":id,"epoch":m.epoch,"step":m.step,"error":why}))
            }
            None => Ok(m.pending(id)),
        }
    }
}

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

/// Go to a step or checkpoint: `{"step", "label"}` of the step now current,
/// or the refusal (409; 400 for a body that names no single target).
pub(super) async fn go_to(handle: &Handle, moves: &Moves, body: GoTo, wait: Duration) -> Answer {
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
    let mut request = Move {
        epoch,
        step,
        label: view
            .history_tree
            .iter()
            .find(|s| s.id == step)
            .map(|s| s.label.clone()),
        result: handle
            .in_epoch(epoch)
            .watch_history(CursorAction::GoTo(step)),
    };
    drop(view);
    let _ = tokio::time::timeout(wait, request.result.changed()).await;
    request
        .answer()
        .unwrap_or_else(|| Ok(moves.remember(request)))
}

async fn get_history(
    State(handle): State<Handle>,
    Extension(moves): Extension<Moves>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    response(moves.read(&handle, query), StatusCode::OK)
}

async fn post_goto(
    State(handle): State<Handle>,
    Extension(moves): Extension<Moves>,
    body: axum::body::Bytes,
) -> Response {
    let outcome = match serde_json::from_slice(&body) {
        Ok(body) => go_to(&handle, &moves, body, WAIT).await,
        Err(e) => Err((StatusCode::BAD_REQUEST, e.to_string())),
    };
    response(outcome, StatusCode::SERVICE_UNAVAILABLE)
}

fn response(outcome: Answer, pending: StatusCode) -> Response {
    match outcome {
        Ok(done) if done["status"] == "pending" => (pending, Json(done)).into_response(),
        Ok(done) => Json(done).into_response(),
        Err((code, why)) => (code, Json(json!({ "error": why }))).into_response(),
    }
}

/// The history routes, for the guarded router.
pub(super) fn routes(moves: Moves) -> Router<Handle> {
    Router::new()
        .route("/api/history", get(get_history))
        .route("/api/history/goto", post(post_goto))
        .layer(Extension(moves))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{At, Author, Command, Session, Transaction};
    use crate::conductor::{UNDO_DEPTH, history::Snapshot, spawn};
    use crate::projects::journal::JournalEvent;

    #[tokio::test]
    async fn a_delayed_move_has_a_receipt_until_its_actual_result() {
        let (handle, _ports, _thread) = spawn(Session::default(), Box::new(|_| true));
        let (writer, events) = crossbeam_channel::unbounded();
        handle.attach_journal(writer);
        let (entered, editor) = crossbeam_channel::unbounded();
        handle.after_cursor(Box::new(move |epoch, cursor, done| {
            entered.send((epoch, cursor, done)).unwrap();
        }));
        let moves = Moves::default();
        let wait = Duration::from_secs(5);
        let edit = |bpm| {
            handle
                .submit(Transaction {
                    author: Author::User,
                    label: format!("Tempo {bpm}"),
                    at: At::Now,
                    cmds: vec![Command::SetTempo { bpm }],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
        };
        edit(91.0);
        let cold = handle.view();
        let snapshot = Snapshot::new(cold.session.project.clone(), vec![]);
        for i in 0..=UNDO_DEPTH {
            edit(100.0 + (i % 40) as f64);
        }
        let target = cold.current_step;
        for superseded in [true, false] {
            let from = handle.view().current_step;
            let pending = go_to(
                &handle,
                &moves,
                GoTo {
                    step: Some(target),
                    checkpoint: None,
                    epoch: None,
                },
                Duration::from_millis(5),
            )
            .await
            .unwrap();
            assert_eq!(
                response(Ok(pending.clone()), StatusCode::SERVICE_UNAVAILABLE).status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
            let id = pending["move_id"].as_u64().unwrap();
            let receipt = || {
                moves
                    .read(&handle, HistoryQuery { move_id: Some(id) })
                    .unwrap()
            };
            assert_eq!(receipt(), pending);
            assert_eq!(handle.view().current_step, from);
            let complete = loop {
                if let JournalEvent::LoadStep(step, done) = events.recv_timeout(wait).unwrap() {
                    assert_eq!(step, target);
                    break done;
                }
            };
            if superseded {
                edit(178.0);
            }
            complete(Ok(snapshot.clone()));
            // The conductor drains journal completions between acknowledged requests.
            for _ in 0..2 {
                handle.set_closing(false).recv_timeout(wait).unwrap();
            }
            if superseded {
                assert!(editor.is_empty());
            } else {
                let (epoch, cursor, done) = editor.recv_timeout(wait).unwrap();
                let view = handle.view();
                assert_eq!(view.current_step, target);
                assert_eq!((epoch, cursor), (view.epoch(), view.cursor_revision));
                assert_eq!(receipt(), pending);
                done(Ok(()));
            }
            let result = receipt();
            if superseded {
                assert_eq!(result["status"], "refused");
                assert!(
                    result["error"]
                        .as_str()
                        .unwrap()
                        .contains("Another edit landed")
                );
                assert_eq!(handle.view().session.project.tempo.bpm, 178.0);
            } else {
                assert_eq!(result["status"], "completed");
                assert_eq!(result["step"], target);
                assert_eq!(handle.view().current_step, target);
            }
            edit(179.0);
            assert_eq!(receipt(), result);
        }
    }
}
