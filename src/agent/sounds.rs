//! The sound library: sounds kept by name, to be found by description and
//! put on a track again, in any project.
//!
//! A sound is a plugin and its complete state.  It lives in
//! `~/.kapellmeister/sounds/` as two files: `<id>.json` (name, plugin, role
//! and tags, which the user may edit) and `<id>.state` (what the plugin
//! saved).  The presets a plugin ships with are in the library too: one
//! list per plugin in `sounds/presets/`, written the first time the plugin
//! runs here.  Nothing of this is part of a project.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::listen;
use super::outside::Outside;
use super::tools::PluginInfo;
use crate::command::NoteSpec;
use crate::conductor;
use crate::engine::bounce::{Patch, render_phrase};
use crate::engine::registry::Registry;
use crate::engine::supervisor::{ListenPoint, Listened, Preset};
use crate::model::{TrackId, mixer::InsertInstance};

/// Length of the audition and of the live fallback, in seconds.
pub(crate) const HEARD: f32 = 2.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    pub name: String,
    /// The plugin's key in the registry, `<format>:<id>`.
    pub plugin: String,
    /// What it is for: bass, lead, pad, kick ...
    pub role: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Who kept it: "you" or an agent's name.  Empty for a preset and for
    /// sounds kept before this was written down.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
}

impl Sound {
    fn read(path: &Path) -> Option<Self> {
        if !path.with_extension("state").is_file() {
            return None;
        }
        serde_json::from_slice(&std::fs::read(path).ok()?)
            .map_err(|e| log::warn!("{}: {e}", path.display()))
            .ok()
    }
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

impl Shipped {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// A preset of this plugin as a sound of the library.
    fn sound(&self, preset: &Preset) -> Sound {
        Sound {
            name: preset.name.clone(),
            plugin: self.plugin.clone(),
            role: preset.category.clone().unwrap_or_default(),
            tags: vec!["preset".into()],
            author: String::new(),
        }
    }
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
// Space for a collision suffix and extension within a 255-byte file name.
const CATALOG_STEM: usize = 220;

fn preset_slot(id: &str) -> Option<(&str, usize)> {
    let (catalog, number) = id.rsplit_once(PRESET)?;
    Some((catalog, number.parse().ok()?))
}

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
            let mut id = match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            };
            // Reserve factory IDs even before the corresponding plugin is installed.
            if preset_slot(&id).is_some() {
                id.push_str("-saved");
            }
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
                let sound = Sound::read(&path)?;
                Some((id, sound))
            })
            .collect();
        sounds.sort_by(|a, b| a.0.cmp(&b.0));
        let saved: BTreeSet<_> = sounds.iter().map(|(id, _)| id.clone()).collect();
        for (file, shipped) in self.shipped(|_| true) {
            sounds.extend(shipped.presets.iter().enumerate().map(|(n, preset)| {
                let sound = shipped.sound(preset);
                let mut id = format!("{file}{PRESET}{n}");
                // Older studios may already have a saved sound with this exact ID.
                if saved.contains(&id) {
                    id.insert_str(0, "preset:");
                }
                (id, sound)
            }));
        }
        sounds
    }

    /// Every plugin's list of presets, by its file's name.
    fn shipped(&self, include: impl Fn(&str) -> bool) -> Vec<(String, Shipped)> {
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
                if !include(&name) {
                    return None;
                }
                let shipped = Shipped::read(&path)?;
                Some((name, shipped))
            })
            .collect();
        lists.sort_by(|a, b| a.0.cmp(&b.0));
        lists
    }

    /// Whether this exact plugin has a catalog, including the original unshortened filenames.
    pub fn indexed(&self, plugin: &str) -> bool {
        let slug = slug(plugin);
        let stem = &slug[..slug.len().min(CATALOG_STEM)];
        let numbered = format!("{stem}--");
        self.shipped(|name| name == slug || name == stem || name.starts_with(&numbered))
            .iter()
            .any(|(_, shipped)| shipped.plugin == plugin)
    }

    /// Keep the list of presets `plugin` ships with.  Says whether it did:
    /// an empty list is not kept, and a list that is there stays, so that a
    /// preset's id keeps meaning the same sound.
    pub fn index(&self, plugin: &str, presets: &[Preset]) -> Result<bool, String> {
        if presets.is_empty() || self.indexed(plugin) {
            return Ok(false);
        }
        let dir = self.dir.join("presets");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let shipped = Shipped {
            plugin: plugin.into(),
            presets: presets.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&shipped).map_err(|e| e.to_string())?;
        let mut stem = slug(plugin);
        stem.truncate(CATALOG_STEM);
        for n in 1..=u32::MAX {
            // A slug contains no double dash, so suffixes cannot take another plugin's base name.
            let name = if n == 1 {
                stem.clone()
            } else {
                format!("{stem}--{n}")
            };
            let path = dir.join(format!("{name}.json"));
            match crate::paths::write_file(&path, &bytes, false) {
                Ok(()) => return Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Another process may have indexed the same plugin since the check above.
                    if Shipped::read(&path).is_some_and(|existing| existing.plugin == plugin) {
                        return Ok(false);
                    }
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Err(format!("too many preset catalogs named {stem}"))
    }

    /// What the sound `id` is loaded from.
    pub fn source(&self, id: &str) -> Result<Source, String> {
        self.find(id).map(|(_, source)| source)
    }

    /// The sound `id`, as [`list`](Self::list) has it, and what it is
    /// loaded from.
    pub fn find(&self, id: &str) -> Result<(Sound, Source), String> {
        let unknown = || format!("there is no sound {id}");
        if let Some(path) = self.kept(id)
            && let Some(sound) = Sound::read(&path)
        {
            let state = std::fs::read(path.with_extension("state"))
                .map_err(|e| format!("cannot read saved sound {id}: {e}"))?;
            return Ok((sound, Source::State(state)));
        }
        let (file, n) =
            preset_slot(id.strip_prefix("preset:").unwrap_or(id)).ok_or_else(unknown)?;
        let (_, shipped) = self
            .shipped(|name| name == file)
            .pop()
            .ok_or_else(unknown)?;
        let preset = shipped.presets.get(n).ok_or_else(unknown)?;
        Ok((shipped.sound(preset), Source::Preset(preset.id.clone())))
    }

    /// When the sound `id` was kept; `None` for a preset.
    pub fn kept_at(&self, id: &str) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.kept(id)?).ok()?.modified().ok()
    }

    /// Where the description of a kept sound `id` would be.
    fn kept(&self, id: &str) -> Option<PathBuf> {
        (!id.is_empty() && id == slug(id)).then(|| self.dir.join(format!("{id}.json")))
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

/// What an audition plays: two held Cs one octave apart, each followed by
/// a short release, at 120 BPM, over [`HEARD`].
pub(crate) fn audition_notes() -> Vec<NoteSpec> {
    let notes = [(0, 48), (1920, 60)].map(|(start, pitch)| NoteSpec {
        start,
        len: 1680,
        pitch,
        vel: None,
        prob: None,
        ratchet: None,
        cond: None,
    });
    notes.into()
}

/// Play the saved patch in its own helper so the tags describe the instrument alone.
fn audition(registry: &Registry, plugin: &str, state: &[u8]) -> Option<Listened> {
    registry.get(plugin)?;
    let rate = 48_000;
    let frames = render_phrase(
        plugin,
        Patch::State(state),
        audition_notes(),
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
    sound: Sound,
) -> Result<String, String> {
    keep_for(outside, registry, playing, track, sound, None)
}

pub(super) fn keep_for(
    outside: &Outside,
    registry: &Registry,
    playing: bool,
    track: TrackId,
    mut sound: Sound,
    owner: Option<(&conductor::Handle, u64, &InsertInstance)>,
) -> Result<String, String> {
    let check_source = || {
        if let Some((conductor, epoch, instance)) = owner {
            let view = conductor.view();
            if view.epoch() != epoch {
                return Err(conductor::REPLACED.to_string());
            }
            if view
                .session
                .project
                .instrument(track)
                .is_none_or(|i| i.instance() != *instance)
            {
                return Err(format!(
                    "{track}'s instrument changed before the sound could be kept"
                ));
            }
        }
        Ok(())
    };
    check_source()?;
    let state = (outside.state)(
        track,
        &sound.plugin,
        owner.map(|(_, epoch, instance)| (epoch, instance)),
    )?;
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
    check_source()?;
    Sounds::at(&outside.home).save(&sound, &state)
}

/// Put the sound `id` into the instrument on `track`.
pub fn put(outside: &Outside, track: TrackId, id: &str) -> Result<(), String> {
    put_for(outside, track, id, None, None)
}

/// [`put`] into the plugin `expected`, for the project of `epoch`: nothing
/// once another project is open.
pub(super) fn put_for(
    outside: &Outside,
    track: TrackId,
    id: &str,
    expected: Option<&str>,
    epoch: Option<u64>,
) -> Result<(), String> {
    let (Sound { plugin, .. }, source) = Sounds::at(&outside.home).find(id)?;
    if let Some(expected) = expected
        && expected != plugin
    {
        return Err(format!(
            "the sound {id} now belongs to {plugin}; this request was for {expected}"
        ));
    }
    match source {
        Source::State(state) => (outside.set_state)(track, &plugin, state, epoch),
        Source::Preset(preset) => (outside.load_preset)(track, &plugin, preset, epoch),
    }
}
