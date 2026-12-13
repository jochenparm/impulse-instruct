//! The studio's own MIDI routes, which outlive projects: kept in
//! `~/.kapellmeister/studio.json`, running whether or not a song plays (and
//! without an audio device), with the open project's routes on top.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::conductor::Shared;
use crate::model::routing::{Route, RouteId};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ClockPortsConfig {
    pub input: Option<String>,
    pub output: Option<String>,
}

impl ClockPortsConfig {
    pub fn check(&self) -> Result<(), String> {
        if self
            .input
            .iter()
            .chain(&self.output)
            .any(|s| s.trim().is_empty())
        {
            return Err("a MIDI clock port needs a name".into());
        }
        if let (Some(input), Some(output)) = (&self.input, &self.output)
            && input.trim().eq_ignore_ascii_case(output.trim())
        {
            return Err("the MIDI clock source and destination must differ".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Studio {
    pub clock: ClockPortsConfig,
    pub routes: Vec<Route>,
    /// The installed device profile ID for each named hardware port.
    pub profiles: BTreeMap<String, String>,
}

impl Studio {
    /// The same routes, each checked, numbered by place from 0.
    pub fn checked(mut self) -> Result<Studio, String> {
        self.clock.check()?;
        for (port, id) in &self.profiles {
            if port.trim().is_empty() {
                return Err("a profiled MIDI port needs a name".into());
            }
            super::device::profile_path(Path::new(""), id)?;
        }
        for (at, route) in self.routes.iter_mut().enumerate() {
            route.id = RouteId(at as u32);
            route
                .check()
                .map_err(|why| format!("studio route {at}: {why}"))?;
        }
        Ok(self)
    }
}

/// Where the studio is kept.
pub fn path() -> PathBuf {
    crate::paths::data_dir().join("studio.json")
}

/// The studio in `file`: an empty one when there is no such file.
pub fn load(file: &Path) -> Result<Studio, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Studio::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
    };
    let studio: Studio = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a studio: {e}", file.display()))?;
    studio.checked()
}

/// Write `studio` to `file` through a temporary file beside it, so a crash
/// leaves the old one whole.
pub fn save(file: &Path, studio: &Studio) -> Result<(), String> {
    let text = serde_json::to_string_pretty(studio).map_err(|e| e.to_string())?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let partial = file.with_extension("json.partial");
    std::fs::write(&partial, text)
        .map_err(|e| format!("cannot write {}: {e}", partial.display()))?;
    std::fs::rename(&partial, file).map_err(|e| format!("cannot replace {}: {e}", file.display()))
}

/// Keep the studio in `file` and put the routes it holds in force.  A file
/// that cannot be read leaves the studio empty, and stays as it is until
/// the studio is next changed.
pub fn open(shared: &Shared, file: PathBuf) {
    match load(&file) {
        Ok(studio) => {
            if !studio.routes.is_empty() {
                log::info!("MIDI: {} studio routes", studio.routes.len());
            }
            shared.set_studio(studio);
        }
        Err(e) => log::error!("MIDI: no studio routes: {e}"),
    }
    shared.set_studio_file(Some(file));
}

/// Replace the studio's routes: checked, saved (when the studio has a
/// file) and then in force.  The studio as it now is.
pub fn update(shared: &Shared, routes: Vec<Route>) -> Result<Studio, String> {
    update_settings(shared, Some(routes), None)
}

/// Update only the supplied settings, including when a route-only client saves.
pub fn update_settings(
    shared: &Shared,
    routes: Option<Vec<Route>>,
    clock: Option<ClockPortsConfig>,
) -> Result<Studio, String> {
    edit(shared, |studio| {
        if let Some(routes) = routes {
            studio.routes = routes;
        }
        if let Some(clock) = clock {
            studio.clock = clock;
        }
    })
}

/// Make the MIDI monitor reload assigned device files on the next port update.
pub(crate) fn reload_profiles(shared: &Shared) {
    let _edit = shared.studio_edit.lock().unwrap_or_else(|e| e.into_inner());
    shared.set_studio((*shared.studio()).clone());
}

/// Apply one change against the latest studio, preserving concurrent edits.
pub(crate) fn edit(shared: &Shared, change: impl FnOnce(&mut Studio)) -> Result<Studio, String> {
    edit_if(shared, |_| true, change)
}

/// Check a displayed target under the same lock as the read, edit and save.
pub(crate) fn edit_if(
    shared: &Shared,
    current: impl FnOnce(&std::sync::Arc<Studio>) -> bool,
    change: impl FnOnce(&mut Studio),
) -> Result<Studio, String> {
    let _edit = shared.studio_edit.lock().unwrap_or_else(|e| e.into_inner());
    let source = shared.studio();
    if !current(&source) {
        return Err("The studio routing changed. Choose the route again.".into());
    }
    let mut studio = (*source).clone();
    change(&mut studio);
    let studio = studio.checked()?;
    if let Some(file) = shared.studio_file() {
        save(&file, &studio)?;
    }
    shared.set_studio(studio.clone());
    Ok(studio)
}
