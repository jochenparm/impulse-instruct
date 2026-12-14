//! Projects by name over HTTP: list, open, new, checkpoint, duplicate and
//! rename.  Names only: no route takes a file path (export and import are
//! for the window).  A project is always saved; a refusal is the handle's.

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
use crate::projects::{Handle as Projects, Named};

type Shared = Extension<Option<Projects>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBody {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Render {
    track: crate::model::TrackId,
    epoch: Option<u64>,
}

impl Render {
    pub(super) async fn run(
        self,
        conductor: &Handle,
        projects: &Option<Projects>,
        author: Author,
        replace: bool,
    ) -> Result<Value, String> {
        let view = conductor.view();
        if self.epoch.is_some_and(|epoch| epoch != view.epoch()) {
            return Err(crate::conductor::REPLACED.into());
        }
        let track = view
            .session
            .project
            .track(self.track)
            .cloned()
            .ok_or("no such track")?;
        let projects = projects.as_ref().map(|p| p.in_epoch(view.epoch()));
        blocking(projects, move |p| {
            let rev = p.render_track(&track, replace, author)?;
            Ok(json!({"rev":rev}))
        })
        .await
    }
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

/// A route whose body is `T`, run against the handle of the project open
/// when it was asked for.
async fn scoped_run<T: DeserializeOwned + Send + 'static>(
    conductor: &Handle,
    projects: Option<Projects>,
    body: &Bytes,
    empty_ok: bool,
    work: impl FnOnce(Projects, T) -> Result<Value, String> + Send + 'static,
) -> Response {
    let projects = scoped(&projects, conductor);
    match parse(body, empty_ok) {
        Ok(body) => run(projects, move |p| work(p, body)).await,
        Err(why) => bad_request(why),
    }
}

async fn post_open(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    scoped_run(&conductor, projects, &body, false, |p, Named { name }| {
        let rev = p.open(&name, Author::Api)?;
        Ok(json!({ "name": name, "rev": rev }))
    })
    .await
}

async fn post_new(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    scoped_run(&conductor, projects, &body, true, |p, NewBody {}| {
        let rev = p.new_project(Author::Api)?;
        Ok(json!({ "name": p.status().name, "rev": rev }))
    })
    .await
}

async fn post_checkpoint(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    scoped_run(&conductor, projects, &body, false, |p, Named { name }| {
        let rev = p.checkpoint(&name, Author::Api)?;
        Ok(json!({ "name": name, "rev": rev }))
    })
    .await
}

async fn post_duplicate(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    scoped_run(&conductor, projects, &body, false, |p, Named { name }| {
        let rev = p.duplicate(&name, Author::Api)?;
        Ok(json!({ "name": name, "rev": rev }))
    })
    .await
}

async fn post_rename(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    scoped_run(&conductor, projects, &body, false, |p, Named { name }| {
        Ok(json!({ "name": p.rename(&name)? }))
    })
    .await
}

async fn post_render<const REPLACE: bool>(
    State(conductor): State<Handle>,
    Extension(projects): Shared,
    body: Bytes,
) -> Response {
    match parse::<Render>(&body, false) {
        Ok(body) => reply(
            body.run(&conductor, &projects, Author::Api, REPLACE)
                .await
                .map_err(|why| (StatusCode::CONFLICT, why)),
        ),
        Err(why) => bad_request(why),
    }
}

/// The project routes, for the guarded router.
pub fn routes(projects: Option<Projects>) -> Router<Handle> {
    Router::new()
        .route("/api/projects", get(get_projects))
        .route("/api/projects/open", post(post_open))
        .route("/api/projects/new", post(post_new))
        .route("/api/projects/checkpoint", post(post_checkpoint))
        .route("/api/projects/duplicate", post(post_duplicate))
        .route("/api/projects/rename", post(post_rename))
        .route("/api/tracks/freeze", post(post_render::<false>))
        .route("/api/tracks/bounce-in-place", post(post_render::<true>))
        .layer(Extension(projects))
}
