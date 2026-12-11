//! MIDI over HTTP: how every route runs now (with the ports there are),
//! the studio's own routes, which outlive projects, and the monitor of
//! everything that comes in and goes out.  The project's routes change
//! through commands like everything else in it.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde::Deserialize;
use serde_json::json;

use crate::conductor::Handle;
use crate::midi::io::MidiRequest;
use crate::midi::monitor::Filter;
use crate::midi::studio;
use crate::model::routing::{Endpoint, Msg, Route};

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
    routes: Option<Vec<Route>>,
    clock: Option<studio::ClockPortsConfig>,
    profiles: Option<std::collections::BTreeMap<String, String>>,
}

/// Replace the studio's routes (their ids are their places in the list).
async fn put_studio(State(handle): State<Handle>, Json(body): Json<StudioBody>) -> Response {
    if body.routes.is_none() && body.clock.is_none() && body.profiles.is_none() {
        return refused(StatusCode::BAD_REQUEST, "supply routes, clock or profiles");
    }
    let check = studio::Studio {
        clock: body.clock.clone().unwrap_or_default(),
        routes: body.routes.clone().unwrap_or_default(),
        profiles: body.profiles.clone().unwrap_or_default(),
    };
    if let Err(why) = check.checked() {
        return refused(StatusCode::BAD_REQUEST, why);
    }
    let shared = handle.shared().clone();
    let done = tokio::task::spawn_blocking(move || {
        studio::edit(&shared, |studio| {
            if let Some(routes) = body.routes {
                studio.routes = routes;
            }
            if let Some(clock) = body.clock {
                studio.clock = clock;
            }
            if let Some(profiles) = body.profiles {
                studio.profiles = profiles;
            }
        })
    })
    .await;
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

/// Messages one injection carries at most.
const MAX_INJECT: usize = 1024;

#[derive(Deserialize)]
struct InjectBody {
    /// Send there.
    to: Option<Endpoint>,
    /// Or take as if arrived from there, through its routes.
    from: Option<Endpoint>,
    messages: Vec<Msg>,
}

/// Send messages to an endpoint now, or feed them to a source's routes.
async fn post_inject(State(handle): State<Handle>, Json(body): Json<InjectBody>) -> Response {
    if body.messages.len() > MAX_INJECT {
        let why = format!("at most {MAX_INJECT} messages at once");
        return refused(StatusCode::BAD_REQUEST, why);
    }
    if let Some(why) = body.messages.iter().find_map(|m| m.check().err()) {
        return refused(StatusCode::BAD_REQUEST, why);
    }
    let count = body.messages.len();
    let request = match (body.to, body.from) {
        (Some(to), None) => MidiRequest::Send {
            to,
            msgs: body.messages,
        },
        (None, Some(from)) => MidiRequest::Arrive {
            from,
            msgs: body.messages,
            at: None,
        },
        _ => {
            let why = "name either \"to\" (send there) or \"from\" (as if it arrived from there)";
            return refused(StatusCode::BAD_REQUEST, why);
        }
    };
    match handle.shared().midi(request) {
        Ok(()) => Json(json!({ "messages": count })).into_response(),
        Err(why) => refused(StatusCode::SERVICE_UNAVAILABLE, why),
    }
}

/// End every note and silence every port in use.
async fn post_panic(State(handle): State<Handle>) -> Response {
    match handle.shared().midi(MidiRequest::Panic) {
        Ok(()) => Json(json!({ "panic": true })).into_response(),
        Err(why) => refused(StatusCode::SERVICE_UNAVAILABLE, why),
    }
}

#[derive(Deserialize)]
struct LearnBody {
    track: Option<crate::model::TrackId>,
    target: Option<crate::model::ParamTarget>,
}

/// Bind the next controller to arrive to a parameter (`{"track", "target":
/// {"insert", "id"}}`), or stop waiting for one (`{}`).
async fn post_learn(State(handle): State<Handle>, Json(body): Json<LearnBody>) -> Response {
    let view = handle.view();
    let target = match (body.track, body.target) {
        (Some(track), Some(param)) => {
            let Some(target) =
                crate::midi::router::LearnTarget::capture(&view.session.project, track, param)
            else {
                return refused(
                    StatusCode::BAD_REQUEST,
                    "there is no plugin in the selected slot",
                );
            };
            Some(target)
        }
        (None, None) => None,
        _ => {
            let why = "name both a track and a target, or neither to stop learning";
            return refused(StatusCode::BAD_REQUEST, why);
        }
    };
    let learning = target.is_some();
    match handle.in_epoch(view.epoch()).learn_controller(target) {
        Ok(()) => Json(json!({ "learning": learning })).into_response(),
        Err(why) => refused(StatusCode::SERVICE_UNAVAILABLE, why),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParameterBody {
    port: String,
    name: String,
    channel: u8,
    value: u16,
}

async fn post_parameter(
    State(handle): State<Handle>,
    Path(id): Path<String>,
    Json(body): Json<ParameterBody>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        crate::midi::device::send(
            handle.shared(),
            &id,
            &body.port,
            &body.name,
            body.channel,
            body.value,
        )
    })
    .await;
    match result {
        Ok(Ok(())) => (StatusCode::ACCEPTED, Json(json!({ "queued": true }))).into_response(),
        Ok(Err(why)) => refused(StatusCode::BAD_REQUEST, why),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The MIDI routes, for the guarded router.
pub fn routes() -> Router<Handle> {
    Router::new()
        .route(
            "/api/midi/devices/{id}/parameter",
            axum::routing::post(post_parameter),
        )
        .route("/api/midi/routes", get(get_routes))
        .route("/api/midi/studio", get(get_studio).put(put_studio))
        .route("/api/midi/monitor", get(get_monitor).post(post_monitor))
        .route("/api/midi/stats", get(get_stats))
        .route("/api/midi/capture", axum::routing::post(post_capture))
        .route("/api/midi/inject", axum::routing::post(post_inject))
        .route("/api/midi/panic", axum::routing::post(post_panic))
        .route("/api/midi/learn", axum::routing::post(post_learn))
}
