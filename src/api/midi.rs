//! MIDI over HTTP: how every route runs now (with the ports there are),
//! the studio's own routes, which outlive projects, and the monitor of
//! everything that comes in and goes out.  The project's routes change
//! through commands like everything else in it.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde::Deserialize;
use serde_json::json;

use crate::conductor::Handle;
use crate::midi::monitor::Filter;
use crate::midi::studio;
use crate::model::routing::Route;

fn refused(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// Every route, studio's and project's: running, off, or waiting for a
/// port; the ports there are and Kapellmeister's virtual ports.
async fn get_routes(State(handle): State<Handle>) -> Response {
    Json(handle.shared().routing()).into_response()
}

async fn get_studio(State(handle): State<Handle>) -> Response {
    Json(handle.shared().studio()).into_response()
}

#[derive(Deserialize)]
struct StudioBody {
    routes: Vec<Route>,
}

/// Replace the studio's routes (their ids are their places in the list).
async fn put_studio(State(handle): State<Handle>, Json(body): Json<StudioBody>) -> Response {
    let routes = body.routes;
    let check = studio::Studio {
        routes: routes.clone(),
    };
    if let Err(why) = check.checked() {
        return refused(StatusCode::BAD_REQUEST, why);
    }
    let shared = handle.shared().clone();
    let done = tokio::task::spawn_blocking(move || studio::update(&shared, routes)).await;
    match done {
        Ok(Ok(studio)) => Json(studio).into_response(),
        Ok(Err(why)) => refused(StatusCode::SERVICE_UNAVAILABLE, why),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Records the monitor answers with at most.
const MAX_RECORDS: usize = 2000;

#[derive(Deserialize, Default)]
#[serde(default)]
struct MonitorQuery {
    /// Records after this one (0: from the oldest kept).
    since: u64,
    limit: Option<usize>,
    filter: Filter,
}

fn monitor(handle: &Handle, q: &MonitorQuery) -> Response {
    let limit = q.limit.unwrap_or(MAX_RECORDS).min(MAX_RECORDS);
    let records = handle.shared().monitor.since(q.since, &q.filter, limit);
    Json(records).into_response()
}

/// The newest records after `since`, unfiltered.
async fn get_monitor(State(handle): State<Handle>, Query(q): Query<MonitorQuery>) -> Response {
    monitor(&handle, &q)
}

/// The same with a filter: `{"since", "limit", "filter": {"when", "dir",
/// "client", "port"}}`.
async fn post_monitor(State(handle): State<Handle>, Json(q): Json<MonitorQuery>) -> Response {
    monitor(&handle, &q)
}

/// Per port and way: counts by kind, an incoming clock's tempo and jitter,
/// notes held over a second.
async fn get_stats(State(handle): State<Handle>) -> Response {
    Json(handle.shared().monitor.stats()).into_response()
}

#[derive(Deserialize)]
struct CaptureBody {
    on: bool,
}

/// Start capturing every record to a new file in the captures folder, or
/// stop.
async fn post_capture(State(handle): State<Handle>, Json(body): Json<CaptureBody>) -> Response {
    let file = body.on.then(|| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        crate::paths::data_dir()
            .join("captures")
            .join(format!("midi-{stamp}.jsonl"))
    });
    match handle.shared().monitor.capture(file) {
        Ok(()) => Json(json!({ "file": handle.shared().monitor.capturing() })).into_response(),
        Err(why) => refused(StatusCode::SERVICE_UNAVAILABLE, why),
    }
}

/// The MIDI routes, for the guarded router.
pub fn routes() -> Router<Handle> {
    Router::new()
        .route("/api/midi/routes", get(get_routes))
        .route("/api/midi/studio", get(get_studio).put(put_studio))
        .route("/api/midi/monitor", get(get_monitor).post(post_monitor))
        .route("/api/midi/stats", get(get_stats))
        .route("/api/midi/capture", axum::routing::post(post_capture))
}
