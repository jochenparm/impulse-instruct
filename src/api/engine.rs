//! The plugin engine over HTTP: the plugins this machine has, the state of
//! each plugin the project runs (a track's instrument or an insert), its
//! window and its parameters, the audio devices, and bouncing.

use std::path::PathBuf;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::conductor::Handle;
use crate::engine::bounce::{self, Bouncer, Order, Studio};
use crate::engine::device;
use crate::engine::meter::{EngineLine, EngineStats};
use crate::engine::registry::{self, Registry};
use crate::engine::supervisor::{ListenPoint, SlotKey, SlotState, StripInfo, Supervisor};
use crate::model::{BusId, InsertId, StripRef, TrackId};

/// What the engine routes reach.  The default has no plugins and no sound.
#[derive(Clone, Default)]
pub struct EngineApi {
    pub registry: Registry,
    /// `None` when no audio device plays.
    pub supervisor: Option<Supervisor>,
    /// What plays, and moving it to another device.
    pub audio: device::Audio,
    /// For rescans.
    pub helper: PathBuf,
    pub data_dir: PathBuf,
    /// The scan of the plugin folders, shared with the window.
    pub rescan: registry::Rescan,
    /// The browser's previews on the output; `None` when no device plays.
    pub previews: Option<crate::engine::preview::Previews>,
    pub bouncer: Bouncer,
    /// Saving and opening projects by name; `None` in tests without them.
    pub projects: Option<crate::projects::Handle>,
    /// The callback's load and errors, while a device plays.
    pub stats: Option<std::sync::Arc<EngineStats>>,
    /// The window's controls, with `--ui-test` only.
    pub ui_tree: Option<crate::ui::probe::Latest>,
}

impl EngineApi {
    pub(crate) fn bounce_rate(&self) -> u32 {
        self.audio
            .info()
            .map(|a| a.sample_rate)
            .filter(|rate| bounce::RATES.contains(rate))
            .unwrap_or(48_000)
    }

    pub(crate) fn start_bounce(
        &self,
        session: crate::command::Session,
        order: Order,
    ) -> Result<PathBuf, String> {
        self.bouncer.start(session, order, self.studio())
    }

    pub fn studio(&self) -> Studio {
        Studio {
            helper: self.helper.clone(),
            registry: self.registry.clone(),
            exports: self.data_dir.join("exports"),
            live: self.supervisor.clone(),
        }
    }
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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    midi_effect: bool,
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
            midi_effect: e.desc.is_midi_effect,
            editor: e.desc.has_editor,
            path: &e.path,
        })
        .collect();
    Json(rows).into_response()
}

async fn post_rescan(Extension(engine): Extension<EngineApi>) -> Response {
    let (helper, data_dir) = (engine.helper.clone(), engine.data_dir.clone());
    let scan = move || {
        let refresh = || registry::refresh(&helper, &data_dir);
        engine.rescan.run(&engine.registry, refresh)
    };
    match tokio::task::spawn_blocking(scan).await {
        Ok(Ok(count)) => Json(json!({ "plugins": count })).into_response(),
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
    Json(json!({ "audio": engine.audio.info(), "strips": strips })).into_response()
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

/// The output to move the sound to: a device's id or name (`None`: the
/// system's default) and frames per callback (`None`: what suits it).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceBody {
    device: Option<String>,
    frames: Option<u32>,
}

async fn post_device(
    Extension(engine): Extension<EngineApi>,
    Json(body): Json<DeviceBody>,
) -> Response {
    if let Some(frames) = body.frames.filter(|f| !device::FRAMES.contains(f)) {
        let (min, max) = (device::FRAMES.start(), device::FRAMES.end());
        let why = format!("frames must be {min} to {max}, not {frames}");
        return refused(StatusCode::BAD_REQUEST, why);
    }
    let switch = move || {
        let device = body.device.as_deref();
        engine.audio.switch(device, body.frames, &engine.data_dir)
    };
    match tokio::task::spawn_blocking(switch).await {
        Ok(Ok(switched)) => Json(switched).into_response(),
        Ok(Err(why)) => refused(StatusCode::CONFLICT, why),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// A stem: a track or a bus.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StemBody {
    track: Option<TrackId>,
    bus: Option<BusId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BounceBody {
    name: Option<String>,
    #[serde(default)]
    from: u64,
    to: Option<u64>,
    tail: Option<f32>,
    sample_rate: Option<u32>,
    #[serde(default)]
    stems: Vec<StemBody>,
}

/// Start bouncing the project as it is now into a new folder in the
/// exports; `GET` follows it.
async fn post_bounce(
    State(handle): State<Handle>,
    Extension(engine): Extension<EngineApi>,
    Json(body): Json<BounceBody>,
) -> Response {
    let mut stems = Vec::new();
    for stem in &body.stems {
        stems.push(match (stem.track, stem.bus) {
            (Some(track), None) => ListenPoint::Track(track),
            (None, Some(bus)) => ListenPoint::Bus(bus),
            _ => return refused(StatusCode::BAD_REQUEST, "a stem is a track or a bus"),
        });
    }
    if matches!(engine.bouncer.status(), bounce::Status::Running { .. }) {
        return refused(StatusCode::CONFLICT, "a bounce is running");
    }
    let order = Order {
        name: body.name.unwrap_or_else(|| "bounce".into()),
        from: body.from,
        to: body.to,
        tail: body.tail.unwrap_or(bounce::TAIL),
        sample_rate: body.sample_rate.unwrap_or_else(|| engine.bounce_rate()),
        stems,
    };
    let session = handle.view().session.clone();
    match engine.start_bounce(session, order) {
        Ok(folder) => {
            let started = json!({ "state": "running", "folder": folder, "progress": 0.0 });
            (StatusCode::ACCEPTED, Json(started)).into_response()
        }
        Err(e) => refused(StatusCode::BAD_REQUEST, e),
    }
}

async fn get_bounce(Extension(engine): Extension<EngineApi>) -> Response {
    Json(engine.bouncer.status()).into_response()
}

#[derive(Serialize)]
struct LevelRow {
    strip: StripRef,
    level: [f32; 2],
    held: [f32; 2],
}

#[derive(Serialize)]
struct EngineRow {
    #[serde(flatten)]
    line: EngineLine,
    /// Plugins that run without real-time priority.
    helpers_without_realtime: usize,
}

/// Every strip's level and the master's, and the engine line.
fn meters(engine: &EngineApi) -> Response {
    let (Some(supervisor), Some(stats)) = (&engine.supervisor, &engine.stats) else {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "no audio device plays");
    };
    let strips: Vec<LevelRow> = supervisor
        .levels()
        .into_iter()
        .map(|l| LevelRow {
            strip: match l.point {
                ListenPoint::Track(track) => StripRef::Track { track },
                ListenPoint::Bus(bus) => StripRef::Bus { bus },
                ListenPoint::Master => StripRef::Master,
            },
            level: l.level,
            held: l.held,
        })
        .collect();
    let status = supervisor.status();
    let running = status.iter().filter(|s| s.state == SlotState::Running);
    let engine = EngineRow {
        line: stats.line(),
        helpers_without_realtime: running.filter(|s| !s.realtime).count(),
    };
    Json(json!({ "strips": strips, "engine": engine })).into_response()
}

async fn get_meters(Extension(engine): Extension<EngineApi>) -> Response {
    meters(&engine)
}

/// Forget the strips' highest samples; answers with the meters.
async fn post_meters_reset(Extension(engine): Extension<EngineApi>) -> Response {
    if let Some(supervisor) = &engine.supervisor {
        supervisor.reset_levels();
    }
    meters(&engine)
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
        .route("/api/audio/device", post(post_device))
        .route("/api/bounce", get(get_bounce).post(post_bounce))
        .route("/api/meters", get(get_meters))
        .route("/api/meters/reset", post(post_meters_reset))
        .layer(Extension(engine))
}
