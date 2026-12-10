//! MIDI routes over HTTP: how every route runs now (with the ports there
//! are), and the studio's own routes, which outlive projects.  The
//! project's routes change through commands like everything else in it.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde::Deserialize;
use serde_json::json;

use crate::conductor::Handle;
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

/// The MIDI routes, for the guarded router.
pub fn routes() -> Router<Handle> {
    Router::new()
        .route("/api/midi/routes", get(get_routes))
        .route("/api/midi/studio", get(get_studio).put(put_studio))
}
