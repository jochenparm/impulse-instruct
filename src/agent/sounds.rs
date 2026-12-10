//! The sound library: sounds kept by name, to be found by description and
//! put on a track again, in any project.
//!
//! A sound is a plugin and its complete state.  It lives in
//! `~/.kapellmeister/sounds/` as two files: `<id>.json` (name, plugin, role
//! and tags, which the user may edit) and `<id>.state` (what the plugin
//! saved).  Nothing here is part of a project.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::listen;
use super::outside::Outside;
use super::tools::PluginInfo;
use crate::engine::supervisor::ListenPoint;
use crate::model::TrackId;

/// Seconds of a playing track that a kept sound is described from.
const HEARD: f32 = 2.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    pub name: String,
    /// The plugin's key in the registry, `<format>:<id>`.
    pub plugin: String,
    /// What it is for: bass, lead, pad, kick ...
    pub role: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// The sounds on disk.
pub struct Sounds {
    dir: PathBuf,
}

/// A file name for `name`: lower-case letters, digits and dashes.
fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        match c.to_ascii_lowercase() {
            c if c.is_ascii_alphanumeric() => slug.push(c),
            _ if !slug.ends_with('-') && !slug.is_empty() => slug.push('-'),
            _ => {}
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "sound".into()
    } else {
        slug.into()
    }
}

impl Sounds {
    /// The sounds kept under `home` (`~/.kapellmeister`).
    pub fn at(home: &Path) -> Sounds {
        Sounds {
            dir: home.join("sounds"),
        }
    }

    /// Keep a sound; answers its id.  A name that is taken gets a number.
    pub fn save(&self, sound: &Sound, state: &[u8]) -> Result<String, String> {
        let within = |e: std::io::Error| format!("{}: {e}", self.dir.display());
        std::fs::create_dir_all(&self.dir).map_err(within)?;
        let about = serde_json::to_vec_pretty(sound).map_err(|e| e.to_string())?;
        let base = slug(&sound.name);
        for n in 1..1000 {
            let id = match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            };
            // The description claims the id; the state follows.
            match crate::paths::write_file(&self.dir.join(format!("{id}.json")), &about, false) {
                Ok(()) => {
                    let state_file = self.dir.join(format!("{id}.state"));
                    crate::paths::write_file(&state_file, state, true).map_err(within)?;
                    return Ok(id);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(within(e)),
            }
        }
        Err(format!("too many sounds are called {base}"))
    }

    /// Every sound that reads, by id.
    pub fn list(&self) -> Vec<(String, Sound)> {
        let Ok(files) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut sounds: Vec<(String, Sound)> = files
            .filter_map(|file| {
                let path = file.ok()?.path();
                let id = path
                    .file_name()?
                    .to_str()?
                    .strip_suffix(".json")?
                    .to_string();
                let sound = serde_json::from_slice(&std::fs::read(&path).ok()?)
                    .map_err(|e| log::warn!("sound {id}: {e}"))
                    .ok()?;
                Some((id, sound))
            })
            .collect();
        sounds.sort_by(|a, b| a.0.cmp(&b.0));
        sounds
    }

    /// The plugin state of a sound.
    pub fn state(&self, id: &str) -> Result<Vec<u8>, String> {
        // An id is a file name of ours, never a path.
        if id.is_empty() || id != slug(id) {
            return Err(format!("there is no sound {id}"));
        }
        std::fs::read(self.dir.join(format!("{id}.state")))
            .map_err(|_| format!("there is no sound {id}"))
    }
}

/// The sounds whose words all occur in `query`, one row each.  A sound of a
/// plugin that is not installed here is said to be so.
pub fn rows(
    sounds: &[(String, Sound)],
    plugins: &[PluginInfo],
    query: Option<&str>,
) -> Vec<String> {
    let words: Vec<String> = query
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    sounds
        .iter()
        .map(|(id, sound)| {
            let plugin = match plugins.iter().find(|p| p.key == sound.plugin) {
                Some(plugin) => plugin.name.clone(),
                None => format!("{}, not installed here", sound.plugin),
            };
            format!(
                "{id}  \"{}\" ({plugin}): {}; {}",
                sound.name,
                sound.role,
                sound.tags.join(", ")
            )
        })
        .filter(|row| {
            let row = row.to_lowercase();
            words.iter().all(|word| row.contains(word))
        })
        .collect()
}

/// Keep the sound the instrument on `track` has right now.  While the song
/// plays, what the track sounds like is added to the tags.
pub fn keep(
    outside: &Outside,
    playing: bool,
    track: TrackId,
    mut sound: Sound,
) -> Result<String, String> {
    let state = (outside.state)(track)?;
    if playing && let Ok(heard) = (outside.ears)(ListenPoint::Track(track), HEARD) {
        for tag in listen::tags(&heard) {
            if !sound.tags.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
                sound.tags.push(tag);
            }
        }
    }
    Sounds::at(&outside.home).save(&sound, &state)
}

/// Put the sound `id` into the instrument on `track`.
pub fn put(outside: &Outside, track: TrackId, id: &str) -> Result<(), String> {
    let state = Sounds::at(&outside.home).state(id)?;
    (outside.set_state)(track, state)
}
