//! HTTP and MCP history moves share a receipt until the conductor finishes.
//! A relative move must be reserved before dispatch, since a second Undo or
//! Redo can otherwise advance the cursor while the first is still pending.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::command::Author;
use crate::conductor::{CursorAction, Handle, HistoryOutcome, REPLACED, View};

// An old snapshot may queue behind project writes. Its receipt survives this HTTP deadline.
pub(super) const WAIT: Duration = Duration::from_secs(60);
type Answer = Result<Value, (StatusCode, String)>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Direction {
    Undo,
    Redo,
}

impl Direction {
    fn name(self) -> &'static str {
        match self {
            Self::Undo => "undo",
            Self::Redo => "redo",
        }
    }
}

#[derive(Clone)]
enum Target {
    Step { id: u64, label: Option<String> },
    Relative(Direction),
}

#[derive(Clone)]
struct Move {
    epoch: u64,
    target: Target,
    result: tokio::sync::watch::Receiver<Option<HistoryOutcome>>,
}

impl Move {
    async fn wait(&mut self, wait: Duration) -> Option<Answer> {
        let _ = tokio::time::timeout(wait, self.result.changed()).await;
        self.answer()
    }

    fn answer(&self) -> Option<Answer> {
        let closed = self.result.has_changed().is_err();
        let result = self.result.borrow();
        match result.as_ref() {
            Some(Ok(Some(moved))) => {
                let mut answer = match &self.target {
                    Target::Step { id, label } => {
                        json!({"step":id, "label":label.as_ref().unwrap_or(&moved.label)})
                    }
                    Target::Relative(_) => json!({"label":moved.label}),
                };
                if let Some(why) = &moved.warning {
                    answer["warning"] = json!(why);
                }
                Some(Ok(answer))
            }
            Some(Ok(None)) => Some(Err((
                StatusCode::CONFLICT,
                match self.target {
                    Target::Step { id, .. } => {
                        format!("step {id} is not in this project's history or is already current")
                    }
                    Target::Relative(direction) => format!("nothing to {}", direction.name()),
                },
            ))),
            Some(Err(why)) => Some(Err((StatusCode::CONFLICT, why.clone()))),
            None if closed => Some(Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "conductor unavailable".into(),
            ))),
            None => None,
        }
    }

    fn receipt(&self, id: u64, answer: Option<Answer>) -> Value {
        let mut receipt = json!({"move_id":id,"epoch":self.epoch});
        match self.target {
            Target::Step { id, .. } => receipt["step"] = json!(id),
            Target::Relative(direction) => receipt["action"] = json!(direction.name()),
        }
        match answer {
            Some(Ok(done)) => {
                receipt["status"] = json!("completed");
                receipt["label"] = done["label"].clone();
                if let Some(why) = done.get("warning") {
                    receipt["warning"] = why.clone();
                }
            }
            Some(Err((code, why))) => {
                receipt["status"] = if code == StatusCode::CONFLICT {
                    json!("refused")
                } else {
                    json!("unavailable")
                };
                receipt["error"] = json!(why);
            }
            None => {
                receipt["status"] = json!("pending");
                receipt["message"] = json!("history move still running");
            }
        }
        receipt
    }
}

#[derive(Default)]
struct Receipts {
    last: u64,
    moves: BTreeMap<u64, Move>,
    // Also covers a dropped HTTP connection. Only a terminal reply to a
    // matching POST or tool call releases the reservation for the next move.
    active: BTreeMap<Direction, u64>,
}

impl Receipts {
    fn remember(&mut self, request: Move) -> u64 {
        self.last += 1;
        let id = self.last;
        let cutoff = id.saturating_sub(256);
        self.moves.retain(|number, m| {
            *number > cutoff || self.active.values().any(|id| id == number) || m.answer().is_none()
        });
        self.moves.insert(id, request);
        id
    }

    fn get(&self, id: u64) -> Result<&Move, (StatusCode, String)> {
        self.moves.get(&id).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("no history move receipt {id}"),
            )
        })
    }

    fn relative(
        &mut self,
        handle: &Handle,
        author: Author,
        direction: Direction,
        body: Relative,
    ) -> Result<(u64, Move), (StatusCode, String)> {
        let epoch = handle.view().epoch();
        if body.epoch.is_some_and(|e| e != epoch) {
            return Err((StatusCode::CONFLICT, REPLACED.into()));
        }
        if let Some(id) = body.move_id {
            let request = self.get(id)?;
            if request.epoch != epoch {
                return Err((StatusCode::CONFLICT, REPLACED.into()));
            }
            if !matches!(request.target, Target::Relative(d) if d == direction) {
                return Err((
                    StatusCode::CONFLICT,
                    format!("history move {id} does not match {}", direction.name()),
                ));
            }
            return Ok((id, request.clone()));
        }
        if let Some(&id) = self.active.get(&direction)
            && self.moves[&id].epoch == epoch
        {
            return Ok((id, self.moves[&id].clone()));
        }
        let action = match direction {
            Direction::Undo => CursorAction::Undo,
            Direction::Redo => CursorAction::Redo,
        };
        let request = Move {
            epoch,
            target: Target::Relative(direction),
            result: handle.in_epoch(epoch).watch_history(author, action),
        };
        let id = self.remember(request.clone());
        self.active.insert(direction, id);
        Ok((id, request))
    }
}

#[derive(Clone, Default)]
pub(super) struct Moves(Arc<Mutex<Receipts>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoryQuery {
    move_id: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(try_from = "BTreeMap<String, u64>")]
pub(super) struct Relative {
    epoch: Option<u64>,
    move_id: Option<u64>,
}

// Omitted fields are optional, but a malformed retry (including a null id)
// must never become a request to move another step.
impl TryFrom<BTreeMap<String, u64>> for Relative {
    type Error = String;

    fn try_from(mut fields: BTreeMap<String, u64>) -> Result<Self, String> {
        let epoch = fields.remove("epoch");
        let move_id = fields.remove("move_id");
        if let Some(name) = fields.keys().next() {
            return Err(format!("unknown history argument {name}"));
        }
        Ok(Self { epoch, move_id })
    }
}

impl Moves {
    fn lock(&self) -> std::sync::MutexGuard<'_, Receipts> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn read(&self, handle: &Handle, query: HistoryQuery) -> Answer {
        let Some(id) = query.move_id else {
            return Ok(tree(&handle.view()));
        };
        let receipts = self.lock();
        let m = receipts.get(id)?;
        Ok(m.receipt(id, m.answer()))
    }

    pub(super) async fn undo_redo(
        &self,
        handle: &Handle,
        author: Author,
        direction: Direction,
        body: Relative,
        wait: Duration,
    ) -> Answer {
        let (id, mut request) = self.lock().relative(handle, author, direction, body)?;
        let Some(answer) = request.wait(wait).await else {
            return Ok(request.receipt(id, None));
        };
        let mut receipts = self.lock();
        if receipts.active.get(&direction) == Some(&id) {
            receipts.active.remove(&direction);
        }
        answer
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
pub(super) async fn go_to(
    handle: &Handle,
    moves: &Moves,
    author: Author,
    body: GoTo,
    wait: Duration,
) -> Answer {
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
        target: Target::Step {
            id: step,
            label: view
                .history_tree
                .iter()
                .find(|s| s.id == step)
                .map(|s| s.label.clone()),
        },
        result: handle
            .in_epoch(epoch)
            .watch_history(author, CursorAction::GoTo(step)),
    };
    drop(view);
    if let Some(answer) = request.wait(wait).await {
        return answer;
    }
    let id = moves.lock().remember(request.clone());
    Ok(request.receipt(id, None))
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
        Ok(body) => go_to(&handle, &moves, Author::Api, body, WAIT).await,
        Err(e) => Err((StatusCode::BAD_REQUEST, e.to_string())),
    };
    response(outcome, StatusCode::SERVICE_UNAVAILABLE)
}

async fn post_relative(
    State(handle): State<Handle>,
    Extension(moves): Extension<Moves>,
    Extension(direction): Extension<Direction>,
    Query(query): Query<HistoryQuery>,
    body: axum::body::Bytes,
) -> Response {
    // Existing callers send an empty body, null or {}.
    let parsed = if body.is_empty() {
        Ok(None)
    } else {
        serde_json::from_slice::<Option<Relative>>(&body)
    };
    let outcome = match parsed {
        Ok(body) => {
            let mut body = body.unwrap_or_default();
            if let Some(id) = query.move_id
                && body.move_id.replace(id).is_some()
            {
                Err((StatusCode::BAD_REQUEST, "supply move_id only once".into()))
            } else {
                moves
                    .undo_redo(&handle, Author::Api, direction, body, WAIT)
                    .await
            }
        }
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
        .route(
            "/api/undo",
            post(post_relative).layer(Extension(Direction::Undo)),
        )
        .route(
            "/api/redo",
            post(post_relative).layer(Extension(Direction::Redo)),
        )
        .route("/api/history", get(get_history))
        .route("/api/history/goto", post(post_goto))
        .layer(Extension(moves))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{At, Author, Command, Session, Transaction};
    use crate::conductor::{CursorStatus, UNDO_DEPTH, history::Snapshot, spawn};
    use crate::projects::journal::JournalEvent;

    fn tempo(handle: &Handle, bpm: f64) {
        handle
            .submit(Transaction {
                author: Author::User,
                label: format!("Tempo {bpm}"),
                at: At::Now,
                cmds: vec![Command::SetTempo { bpm }],
            })
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_delayed_editor_failure_stays_on_its_completed_receipt() {
        let (handle, _ports, _thread) = spawn(Session::default(), Box::new(|_| true));
        tempo(&handle, 90.0);
        let previous = handle.view().current_step;
        tempo(&handle, 105.0);
        let (entered, editor) = crossbeam_channel::unbounded();
        handle.after_cursor(Box::new(move |_, _, done| entered.send(done).unwrap()));
        let moves = Moves::default();
        let pending = moves
            .undo_redo(
                &handle,
                Author::Api,
                Direction::Undo,
                Relative::default(),
                Duration::ZERO,
            )
            .await
            .unwrap();
        let id = pending["move_id"].as_u64().unwrap();
        let wait = Duration::from_secs(2);
        editor.recv_timeout(wait).unwrap()(Err("editor stopped".into()));
        let retry = Relative {
            epoch: None,
            move_id: Some(id),
        };
        let completed = moves
            .undo_redo(&handle, Author::Api, Direction::Undo, retry, wait)
            .await
            .unwrap();
        assert!(
            completed["warning"]
                .as_str()
                .unwrap()
                .contains("editor stopped")
        );
        assert_eq!(handle.view().current_step, previous);
        tempo(&handle, 127.0);
        let saved = moves
            .read(&handle, HistoryQuery { move_id: Some(id) })
            .unwrap();
        assert_eq!(saved["status"], "completed");
        assert_eq!(saved["label"], completed["label"]);
        assert_eq!(saved["warning"], completed["warning"]);
    }

    #[tokio::test]
    async fn retrying_a_delayed_undo_or_redo_only_moves_once() {
        let (handle, _ports, _thread) = spawn(Session::default(), Box::new(|_| true));
        let (writer, events) = crossbeam_channel::unbounded();
        handle.attach_journal(writer);
        let moves = Moves::default();
        let wait = Duration::from_secs(5);
        let edit = |bpm| tempo(&handle, bpm);
        let root = handle.view().current_step;
        edit(91.0);
        let cold = handle.view();
        let snapshot = Snapshot::new(cold.session.project.clone(), vec![]);
        edit(99.0);
        let second = handle.view().current_step;
        // Only the first edit must load from the writer. Reach it from both sides.
        for n in 1..UNDO_DEPTH {
            edit(100.0 + (n % 40) as f64);
        }
        for (direction, from, label) in [
            (Direction::Undo, second, "Tempo 99"),
            (Direction::Redo, root, "Tempo 91"),
        ] {
            handle.go_to(from).recv_timeout(wait).unwrap();
            let start = handle.view().session.project.rev;
            let submit = |move_id| {
                moves.undo_redo(
                    &handle,
                    Author::Api,
                    direction,
                    Relative {
                        epoch: None,
                        move_id,
                    },
                    Duration::from_millis(5),
                )
            };
            let (first, retry) = tokio::join!(submit(None), submit(None));
            let pending = first.unwrap();
            assert_eq!(pending["status"], "pending");
            assert_eq!(pending, retry.unwrap());
            let id = pending["move_id"].as_u64().unwrap();
            assert_eq!(submit(Some(id)).await.unwrap(), pending);
            let wrong = if direction == Direction::Undo {
                Direction::Redo
            } else {
                Direction::Undo
            };
            let retry = Relative {
                epoch: None,
                move_id: Some(id),
            };
            assert_eq!(
                moves
                    .undo_redo(&handle, Author::Api, wrong, retry, wait)
                    .await
                    .unwrap_err()
                    .0,
                StatusCode::CONFLICT
            );
            let read = || {
                moves
                    .read(&handle, HistoryQuery { move_id: Some(id) })
                    .unwrap()
            };
            assert_eq!(read(), pending);
            let complete = loop {
                if let JournalEvent::LoadStep(step, done) = events.recv_timeout(wait).unwrap() {
                    assert_eq!(step, cold.current_step);
                    break done;
                }
            };
            complete(Ok(snapshot.clone()));
            for _ in 0..2 {
                handle.set_closing(false).recv_timeout(wait).unwrap();
            }
            assert_eq!(read()["status"], "completed");
            assert_eq!(read()["label"], label);
            assert_eq!(submit(None).await.unwrap()["label"], label);
            assert_eq!(submit(Some(id)).await.unwrap()["label"], label);
            assert_eq!(handle.view().current_step, cold.current_step);
            assert_eq!(handle.view().session.project.rev, start + 1);
            assert!(
                !events
                    .try_iter()
                    .any(|e| matches!(e, JournalEvent::LoadStep(..)))
            );
            // A new call is now free to take one more step.
            moves
                .undo_redo(&handle, Author::Api, direction, Relative::default(), wait)
                .await
                .unwrap();
            assert_eq!(handle.view().session.project.rev, start + 2);
            assert_eq!(submit(Some(id)).await.unwrap()["label"], label);
            assert_eq!(handle.view().session.project.rev, start + 2);
            if direction == Direction::Redo {
                handle
                    .open(Session::default(), vec![], Author::User, "replacement")
                    .recv_timeout(wait)
                    .unwrap();
                assert_eq!(submit(Some(id)).await.unwrap_err().1, REPLACED);
                assert_eq!(read()["label"], label);
            }
        }
    }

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
        let edit = |bpm| tempo(&handle, bpm);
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
                Author::Api,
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
                assert_eq!(view.cursor_status, CursorStatus::Restoring);
                let mut answer = moves.lock().get(id).unwrap().result.clone();
                done(Ok(()));
                tokio::time::timeout(wait, answer.changed())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(handle.view().cursor_status, CursorStatus::Ready);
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
