//! The plugin engine over HTTP: the plugins this machine has, the state of
//! each plugin the project runs (a track's instrument or an insert), its
//! window and its parameters, and the audio devices.

use std::path::PathBuf;

use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::conductor::Handle;
use crate::engine::device::{self, AudioInfo};
use crate::engine::registry::{self, Registry};
use crate::engine::supervisor::{SlotKey, StripInfo, Supervisor};
use crate::model::{InsertId, TrackId};

/// What the engine routes reach.  The default has no plugins and no sound.
#[derive(Clone, Default)]
pub struct EngineApi {
    pub registry: Registry,
    /// `None` when no audio device plays.
    pub supervisor: Option<Supervisor>,
    pub audio: Option<AudioInfo>,
    /// For rescans.
    pub helper: PathBuf,
    pub data_dir: PathBuf,
}

fn refused(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

#[derive(Serialize)]
struct PluginRow<'a> {
    key: &'a str,
    name: &'a str,
    vendor: &'a str,
    version: &'a str,
    format: &'static str,
    instrument: bool,
    editor: bool,
    path: &'a std::path::Path,
}

async fn get_plugins(Extension(engine): Extension<EngineApi>) -> Response {
    let list = engine.registry.list();
    let rows: Vec<PluginRow> = list
        .iter()
        .map(|e| PluginRow {
            key: &e.key,
            name: &e.desc.name,
            vendor: &e.desc.vendor,
            version: &e.desc.version,
            format: registry::format_name(e.format),
            instrument: e.desc.is_instrument,
            editor: e.desc.has_editor,
            path: &e.path,
        })
        .collect();
    Json(rows).into_response()
}

async fn post_rescan(Extension(engine): Extension<EngineApi>) -> Response {
    let (helper, data_dir) = (engine.helper.clone(), engine.data_dir.clone());
    match tokio::task::spawn_blocking(move || registry::refresh(&helper, &data_dir)).await {
        Ok(Ok(entries)) => {
            let count = entries.len();
            engine.registry.set(entries);
            Json(json!({ "plugins": count })).into_response()
        }
        Ok(Err(e)) => refused(StatusCode::SERVICE_UNAVAILABLE, e),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_engine(Extension(engine): Extension<EngineApi>) -> Response {
    let strips = engine
        .supervisor
        .as_ref()
        .map(|s| s.status().as_ref().clone())
        .unwrap_or_default();
    Json(json!({ "audio": engine.audio, "strips": strips })).into_response()
}

/// Run `ask` on the supervisor off the async workers.
async fn supervised<T: Serialize + Send + 'static>(
    engine: EngineApi,
    ask: impl FnOnce(&Supervisor) -> Result<T, String> + Send + 'static,
) -> Response {
    let Some(supervisor) = engine.supervisor else {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "no audio device plays");
    };
    match tokio::task::spawn_blocking(move || ask(&supervisor)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(e)) => refused(StatusCode::CONFLICT, e),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The plugin as the supervisor sees it now.
fn strip(supervisor: &Supervisor, slot: SlotKey) -> Result<StripInfo, String> {
    let status = supervisor.status();
    let found = status.iter().find(|s| s.slot == slot).cloned();
    found.ok_or_else(|| match slot {
        SlotKey::Instrument { track } => format!("track {} has no instrument", track.0),
        SlotKey::Insert { insert } => format!("{insert} is not running"),
    })
}

/// A plugin: a track's instrument, or an insert.
#[derive(Deserialize)]
struct SlotBody {
    track: Option<TrackId>,
    insert: Option<InsertId>,
}

impl SlotBody {
    fn slot(&self) -> Option<SlotKey> {
        match (self.track, self.insert) {
            (Some(track), None) => Some(SlotKey::Instrument { track }),
            (None, Some(insert)) => Some(SlotKey::Insert { insert }),
            _ => None,
        }
    }
}

fn no_slot() -> Response {
    let why = "name a track (for its instrument) or an insert";
    refused(StatusCode::BAD_REQUEST, why)
}

#[derive(Deserialize)]
struct EditorBody {
    #[serde(flatten)]
    plugin: SlotBody,
    open: bool,
}

/// Open or close the plugin's window; answers with the plugin.
async fn post_editor(
    Extension(engine): Extension<EngineApi>,
    Json(body): Json<EditorBody>,
) -> Response {
    let Some(slot) = body.plugin.slot() else {
        return no_slot();
    };
    supervised(engine, move |s| {
        s.slot_editor(slot, body.open)?;
        strip(s, slot)
    })
    .await
}

/// Restart a crashed or failed plugin; answers with the plugin.
async fn post_reload(
    Extension(engine): Extension<EngineApi>,
    Json(body): Json<SlotBody>,
) -> Response {
    let Some(slot) = body.slot() else {
        return no_slot();
    };
    supervised(engine, move |s| {
        s.slot_reload(slot)?;
        strip(s, slot)
    })
    .await
}

async fn get_params(
    Extension(engine): Extension<EngineApi>,
    Query(q): Query<SlotBody>,
) -> Response {
    let Some(slot) = q.slot() else {
        return no_slot();
    };
    supervised(engine, move |s| s.slot_params(slot)).await
}

async fn get_devices() -> Response {
    match tokio::task::spawn_blocking(device::devices).await {
        Ok(names) => Json(names).into_response(),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The engine routes, for the guarded router.
pub fn routes(engine: EngineApi) -> Router<Handle> {
    Router::new()
        .route("/api/plugins", get(get_plugins))
        .route("/api/plugins/rescan", post(post_rescan))
        .route("/api/engine", get(get_engine))
        .route("/api/engine/editor", post(post_editor))
        .route("/api/engine/reload", post(post_reload))
        .route("/api/engine/params", get(get_params))
        .route("/api/audio/devices", get(get_devices))
        .layer(Extension(engine))
}
