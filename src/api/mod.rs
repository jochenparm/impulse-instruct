//! The HTTP API: bound to loopback unless `--api-host` says otherwise, and
//! always behind [`guard`].  Commands go to the conductor like any other
//! author's (see [`cmd`]); the plugin engine has its own routes
//! ([`engine`]).

pub mod cmd;
pub mod engine;
pub mod guard;
mod mcp;
pub mod midi;
pub mod projects;

pub use engine::EngineApi;

use axum::{Json, Router, routing::get};
use serde::Serialize;

#[derive(Serialize)]
struct Status {
    name: &'static str,
    version: &'static str,
}

async fn get_status() -> Json<Status> {
    Json(Status {
        name: "Kapellmeister",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Every route, with the guard in front of all of them.
pub fn build_router(
    guard: guard::Guard,
    handle: crate::conductor::Handle,
    engine: EngineApi,
) -> Router {
    Router::new()
        .route("/api/status", get(get_status))
        .merge(cmd::routes())
        .merge(mcp::routes(handle.clone(), engine.projects.clone()))
        .merge(projects::routes(engine.projects.clone()))
        .merge(engine::routes(engine))
        .merge(midi::routes())
        .layer(axum::middleware::from_fn_with_state(guard, guard::guard_mw))
        .with_state(handle)
}

pub async fn run_server(
    host: std::net::IpAddr,
    port: u16,
    guard: guard::Guard,
    handle: crate::conductor::Handle,
    engine: EngineApi,
) -> anyhow::Result<()> {
    let addr = std::net::SocketAddr::new(host, port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    log::info!(
        "HTTP API listening on http://{addr}{}",
        if guard.token.is_some() {
            " (Bearer token required)"
        } else {
            ""
        }
    );
    axum::serve(listener, build_router(guard, handle, engine)).await?;
    Ok(())
}
