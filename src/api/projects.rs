//! Saving and opening projects by name over HTTP.  Names only: no route
//! takes a file path (export and import are for the window).

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router, routing::get, routing::post};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::command::Author;
use crate::conductor::Handle;
use crate::projects::Handle as Projects;

type Shared = Extension<Option<Projects>>;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveBody {
    name: Option<String>,
    replace: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenBody {
    name: String,
    discard: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBody {
    discard: Option<bool>,
}

/// The projects and what is open: the same for HTTP and MCP.  Blocking.
pub(super) fn listing(projects: &Projects) -> Result<Value, String> {
    Ok(json!({ "current": projects.status(), "projects": projects.list()? }))
}

/// The handle for a change asked for while the project of `conductor`'s
/// epoch is open: it does nothing once another one is.
pub(super) fn scoped(projects: &Option<Projects>, conductor: &Handle) -> Option<Projects> {
    let epoch = conductor.view().epoch();
    projects.as_ref().map(|p| p.in_epoch(epoch))
}

/// Run `work` on a blocking thread against the handle.
pub(super) async fn blocking(
    projects: Option<Projects>,
    work: impl FnOnce(Projects) -> Result<Value, String> + Send + 'static,
) -> Result<Value, String> {
    let projects = projects.ok_or("projects are not available here")?;
    tokio::task::spawn_blocking(move || work(projects))
        .await
        .map_err(|e| e.to_string())?
}

fn reply(result: Result<Value, (StatusCode, String)>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err((code, message)) => (code, Json(json!({ "error": message }))).into_response(),
    }
}

/// The body as `T`; an empty one is `{}` where every field is optional.
fn parse<T: DeserializeOwned>(bytes: &Bytes, empty_ok: bool) -> Result<T, String> {
    let bytes = if bytes.is_empty() && empty_ok {
        &b"{}"[..]
    } else {
        bytes
    };
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

/// A body that does not fit.
fn bad_request(why: String) -> Response {
    reply(Err((StatusCode::BAD_REQUEST, why)))
}

async fn run(
    projects: Option<Projects>,
    work: impl FnOnce(Projects) -> Result<Value, String> + Send + 'static,
) -> Response {
    reply(
        blocking(projects, work)
            .await
            .map_err(|reason| (StatusCode::CONFLICT, reason)),
    )
}

async fn get_projects(Extension(projects): Shared) -> Response {
    run(projects, |p| listing(&p)).await
}

async fn post_save(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    let projects = scoped(&projects, &conductor);
    let body: SaveBody = match parse(&body, true) {
        Ok(body) => body,
        Err(why) => return bad_request(why),
    };
    run(projects, move |p| {
        let name = match body.name {
            Some(name) => p.save_as(&name, body.replace.unwrap_or(false))?,
            None => p.save()?,
        };
        Ok(json!({ "name": name }))
    })
    .await
}

async fn post_open(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    let projects = scoped(&projects, &conductor);
    let body: OpenBody = match parse(&body, false) {
        Ok(body) => body,
        Err(why) => return bad_request(why),
    };
    run(projects, move |p| {
        let rev = p.open(&body.name, body.discard.unwrap_or(false), Author::Api)?;
        Ok(json!({ "name": body.name, "rev": rev }))
    })
    .await
}

async fn post_new(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    let projects = scoped(&projects, &conductor);
    let body: NewBody = match parse(&body, true) {
        Ok(body) => body,
        Err(why) => return bad_request(why),
    };
    run(projects, move |p| {
        let rev = p.new_project(body.discard.unwrap_or(false), Author::Api)?;
        Ok(json!({ "rev": rev }))
    })
    .await
}

/// The project routes, for the guarded router.
pub fn routes(projects: Option<Projects>) -> Router<Handle> {
    Router::new()
        .route("/api/projects", get(get_projects))
        .route("/api/projects/save", post(post_save))
        .route("/api/projects/open", post(post_open))
        .route("/api/projects/new", post(post_new))
        .layer(Extension(projects))
}
