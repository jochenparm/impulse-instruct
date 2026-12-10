//! The sound library: sounds kept by name, to be found by description and
//! put on a track again, in any project.
//!
//! A sound is a plugin and its complete state.  It lives in
//! `~/.kapellmeister/sounds/` as two files: `<id>.json` (name, plugin, role
//! and tags, which the user may edit) and `<id>.state` (what the plugin
//! saved).  The presets a plugin ships with are in the library too: one
//! list per plugin in `sounds/presets/`, written the first time the plugin
//! runs here.  Nothing of this is part of a project.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::listen;
use super::outside::Outside;
use super::tools::PluginInfo;
use crate::command::NoteSpec;
use crate::engine::bounce::render_phrase;
use crate::engine::registry::Registry;
use crate::engine::supervisor::{ListenPoint, Listened, Preset};
use crate::model::TrackId;

/// Length of the audition and of the live fallback, in seconds.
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
#[derive(Clone)]
pub struct Sounds {
    dir: PathBuf,
}

/// The presets of one plugin, as its list is kept.
#[derive(Serialize, Deserialize)]
struct Shipped {
    plugin: String,
    presets: Vec<Preset>,
}

/// What a sound of the library is loaded from.
#[derive(Debug, PartialEq)]
pub enum Source {
    /// A plugin state that was kept.
    State(Vec<u8>),
    /// A preset of the plugin, by the id the plugin gave it.
    Preset(String),
}

/// What ends the id of a preset: its place in its plugin's list follows.
const PRESET: &str = "-preset-";

/// A file name for `name`: lower-case letters, digits and dashes.
pub(crate) fn slug(name: &str) -> String {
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
            let description = self.dir.join(format!("{id}.json"));
            if description.try_exists().map_err(within)? {
                continue;
            }
            // Reserve the state first. Publishing the description makes the pair visible.
            let state_file = self.dir.join(format!("{id}.state"));
            match crate::paths::write_file(&state_file, state, false) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(within(e)),
            }
            if let Err(e) = crate::paths::write_file(&description, &about, false) {
                std::fs::remove_file(&state_file).map_err(within)?;
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    continue;
                }
                return Err(within(e));
            }
            return Ok(id);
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
                if !path.with_extension("state").is_file() {
                    return None;
                }
                let sound = serde_json::from_slice(&std::fs::read(&path).ok()?)
                    .map_err(|e| log::warn!("sound {id}: {e}"))
                    .ok()?;
                Some((id, sound))
            })
            .collect();
        sounds.sort_by(|a, b| a.0.cmp(&b.0));
        for (file, shipped) in self.shipped() {
            sounds.extend(shipped.presets.iter().enumerate().map(|(n, preset)| {
                let sound = Sound {
                    name: preset.name.clone(),
                    plugin: shipped.plugin.clone(),
                    role: preset.category.clone().unwrap_or_default(),
                    tags: vec!["preset".into()],
                };
                (format!("{file}{PRESET}{n}"), sound)
            }));
        }
        sounds
    }

    /// Every plugin's list of presets, by its file's name.
    fn shipped(&self) -> Vec<(String, Shipped)> {
        let Ok(files) = std::fs::read_dir(self.dir.join("presets")) else {
            return Vec::new();
        };
        let mut lists: Vec<(String, Shipped)> = files
            .filter_map(|file| {
                let path = file.ok()?.path();
                let name = path
                    .file_name()?
                    .to_str()?
                    .strip_suffix(".json")?
                    .to_string();
                let shipped = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
                Some((name, shipped))
            })
            .collect();
        lists.sort_by(|a, b| a.0.cmp(&b.0));
        lists
    }

    fn shipped_file(&self, plugin: &str) -> PathBuf {
        self.dir
            .join("presets")
            .join(format!("{}.json", slug(plugin)))
    }

    /// Whether the presets of `plugin` were listed before.
    pub fn indexed(&self, plugin: &str) -> bool {
        self.shipped_file(plugin).exists()
    }

    /// Keep the list of presets `plugin` ships with.  Says whether it did:
    /// an empty list is not kept, and a list that is there stays, so that a
    /// preset's id keeps meaning the same sound.
    pub fn index(&self, plugin: &str, presets: &[Preset]) -> Result<bool, String> {
        if presets.is_empty() {
            return Ok(false);
        }
        let path = self.shipped_file(plugin);
        let within = |e: std::io::Error| format!("{}: {e}", path.display());
        std::fs::create_dir_all(self.dir.join("presets")).map_err(within)?;
        let shipped = Shipped {
            plugin: plugin.into(),
            presets: presets.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&shipped).map_err(|e| e.to_string())?;
        match crate::paths::write_file(&path, &bytes, false) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(within(e)),
        }
    }

    /// What the sound `id` is loaded from.
    pub fn source(&self, id: &str) -> Result<Source, String> {
        let unknown = || format!("there is no sound {id}");
        // An id is a file name of ours, never a path.
        if id.is_empty() || id != slug(id) {
            return Err(unknown());
        }
        if self.dir.join(format!("{id}.json")).is_file() {
            return std::fs::read(self.dir.join(format!("{id}.state")))
                .map(Source::State)
                .map_err(|e| format!("cannot read saved sound {id}: {e}"));
        }
        let (file, n) = id.rsplit_once(PRESET).ok_or_else(unknown)?;
        let n: usize = n.parse().map_err(|_| unknown())?;
        let lists = self.shipped();
        let (_, shipped) = lists
            .iter()
            .find(|(name, _)| name == file)
            .ok_or_else(unknown)?;
        let preset = shipped.presets.get(n).ok_or_else(unknown)?;
        Ok(Source::Preset(preset.id.clone()))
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

/// Play the saved patch in its own helper so the tags describe the instrument alone.
fn audition(registry: &Registry, plugin: &str, state: &[u8]) -> Option<Listened> {
    registry.get(plugin)?;
    // Two held Cs one octave apart, each followed by a short release at 120 BPM.
    let notes = [(0, 48), (1920, 60)].map(|(start, pitch)| NoteSpec {
        start,
        len: 1680,
        pitch,
        vel: None,
        prob: None,
        ratchet: None,
        cond: None,
    });
    let rate = 48_000;
    let frames = render_phrase(
        plugin,
        Some(state),
        notes.into(),
        HEARD,
        rate,
        &crate::paths::km_host(),
        registry,
    )
    .inspect_err(|why| log::warn!("Could not audition {plugin} for sound tags: {why}"))
    .ok()?;
    Some(Listened {
        sample_rate: rate,
        frames,
    })
}

/// Keep the instrument state and add tags measured from that patch.
pub fn keep(
    outside: &Outside,
    registry: &Registry,
    playing: bool,
    track: TrackId,
    mut sound: Sound,
) -> Result<String, String> {
    let state = (outside.state)(track)?;
    let heard = audition(registry, &sound.plugin, &state).or_else(|| {
        if playing {
            (outside.ears)(ListenPoint::Track(track), HEARD).ok()
        } else {
            None
        }
    });
    if let Some(heard) = heard {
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
    match Sounds::at(&outside.home).source(id)? {
        Source::State(state) => (outside.set_state)(track, state),
        Source::Preset(preset) => (outside.load_preset)(track, preset),
    }
}
