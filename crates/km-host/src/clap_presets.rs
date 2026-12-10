//! A CLAP plugin's presets: found through every provider of its preset
//! discovery factory, loaded through its `clap.preset-load` extension.

use std::ffi::{CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use clack_extensions::preset_discovery::prelude::*;
use clack_host::prelude::*;
use km_ipc::wire::Preset;

/// The most presets a plugin lists.
const MOST: usize = 10_000;

/// Where a preset lives, as the plugin's preset-load extension takes it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum Found {
    Plugin { key: Option<String> },
    File { path: PathBuf, key: Option<String> },
}

impl Found {
    /// The preset's id: stable from run to run.
    pub fn id(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_id(id: &str) -> Result<Found, String> {
        serde_json::from_str(id).map_err(|_| format!("{id} is not a CLAP preset id"))
    }

    /// The location and load key, as C strings that live as long as `self`.
    pub fn raw(&self) -> Result<(Option<CString>, Option<CString>), String> {
        let c = |s: &[u8]| CString::new(s).map_err(|_| "a NUL in a preset id".to_string());
        let (path, key) = match self {
            Found::Plugin { key } => (None, key),
            Found::File { path, key } => (Some(c(path.as_os_str().as_bytes())?), key),
        };
        let key = key.as_deref().map(|k| c(k.as_bytes())).transpose()?;
        Ok((path, key))
    }
}

/// What the providers declare: the places to look and the file types.
#[derive(Default)]
struct Index {
    plugin: bool,
    places: Vec<PathBuf>,
    /// File extensions without the dot; an empty one takes every file.
    extensions: Vec<String>,
}

impl IndexerImpl for Index {
    fn declare_filetype(&mut self, file_type: FileType) -> Result<(), HostError> {
        let extension = file_type.file_extension.map(|e| e.to_string_lossy());
        self.extensions
            .push(extension.unwrap_or_default().into_owned());
        Ok(())
    }

    fn declare_location(&mut self, location: LocationInfo) -> Result<(), HostError> {
        match location.location {
            Location::Plugin => self.plugin = true,
            Location::File { path } => {
                let path = PathBuf::from(OsStr::from_bytes(path.to_bytes()));
                self.places.push(path);
            }
        }
        Ok(())
    }

    fn declare_soundpack(&mut self, _soundpack: Soundpack) -> Result<(), HostError> {
        Ok(())
    }
}

/// One preset as the provider describes it.
struct Described {
    name: Option<String>,
    key: Option<String>,
    plugins: Vec<(String, String)>,
    features: Vec<String>,
}

/// The presets the provider describes at one location.
#[derive(Default)]
struct Receiver {
    presets: Vec<Described>,
}

impl MetadataReceiverImpl for Receiver {
    fn on_error(&mut self, _error_code: i32, error_message: Option<&CStr>) {
        if let Some(message) = error_message {
            eprintln!("km-host: preset discovery: {}", message.to_string_lossy());
        }
    }

    fn begin_preset(
        &mut self,
        name: Option<&CStr>,
        load_key: Option<&CStr>,
    ) -> Result<(), HostError> {
        let text = |s: Option<&CStr>| s.map(|s| s.to_string_lossy().into_owned());
        self.presets.push(Described {
            name: text(name),
            key: text(load_key),
            plugins: Vec::new(),
            features: Vec::new(),
        });
        Ok(())
    }

    fn add_plugin_id(&mut self, plugin_id: UniversalPluginId) {
        if let Some(preset) = self.presets.last_mut() {
            preset.plugins.push((
                plugin_id.abi.to_string_lossy().into_owned(),
                plugin_id.id.to_string_lossy().into_owned(),
            ));
        }
    }

    fn set_soundpack_id(&mut self, _soundpack_id: &CStr) {}

    fn set_flags(&mut self, _flags: Flags) {}

    fn add_creator(&mut self, _creator: &CStr) {}

    fn set_description(&mut self, _description: &CStr) {}

    fn set_timestamps(&mut self, _creation: Option<Timestamp>, _modification: Option<Timestamp>) {}

    fn add_feature(&mut self, feature: &CStr) {
        if let Some(preset) = self.presets.last_mut() {
            preset.features.push(feature.to_string_lossy().into_owned());
        }
    }

    fn add_extra_info(&mut self, _key: &CStr, _value: &CStr) {}
}

/// Files under `place` whose extension is one of `extensions`, sorted.
fn files(place: &Path, extensions: &[String], out: &mut Vec<PathBuf>) {
    let Ok(dir) = std::fs::read_dir(place) else {
        if place.is_file() {
            out.push(place.to_path_buf());
        }
        return;
    };
    let mut entries: Vec<PathBuf> = dir.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if out.len() >= MOST {
            return;
        }
        if path.is_dir() {
            files(&path, extensions, out);
        } else {
            let extension = path.extension().map(|e| e.to_string_lossy());
            let wanted = extensions.iter().any(|w| {
                w.is_empty()
                    || extension
                        .as_deref()
                        .is_some_and(|e| e.eq_ignore_ascii_case(w))
            });
            if wanted || extensions.is_empty() {
                out.push(path);
            }
        }
    }
}

/// Every preset the entry's providers know for plugin `plugin_id`.
pub fn discover(entry: &PluginEntry, plugin_id: &str, info: &HostInfo) -> Vec<(Preset, Found)> {
    let Some(factory) = entry.get_factory::<PresetDiscoveryFactory>() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for descriptor in factory.provider_descriptors() {
        let Some(id) = descriptor.id() else {
            continue;
        };
        let mut provider = match Provider::instantiate(Index::default(), entry, id, info) {
            Ok(provider) => provider,
            Err(e) => {
                eprintln!("km-host: preset provider {}: {e}", id.to_string_lossy());
                continue;
            }
        };
        let index = provider.indexer();
        let plugin = index.plugin;
        let (places, extensions) = (index.places.clone(), index.extensions.clone());
        let mut look = |provider: &mut Provider<Index>, at: Option<(&Path, &Path)>| {
            let mut receiver = Receiver::default();
            let location = match at {
                None => {
                    provider.get_metadata(Location::Plugin, &mut receiver);
                    None
                }
                Some((file, root)) => {
                    let Ok(path) = CString::new(file.as_os_str().as_bytes()) else {
                        return;
                    };
                    provider.get_metadata(Location::File { path: &path }, &mut receiver);
                    Some((file, root))
                }
            };
            for described in receiver.presets {
                let ours = described.plugins.is_empty()
                    || described
                        .plugins
                        .iter()
                        .any(|(abi, id)| abi == "clap" && id == plugin_id);
                if !ours || found.len() >= MOST {
                    continue;
                }
                let (name, category, place) = match location {
                    None => {
                        let category = described.features.first().cloned();
                        (described.name, category, None)
                    }
                    Some((file, root)) => {
                        // A folder inside the location names the kind of sound.
                        let folder = file.parent().filter(|p| *p != root);
                        let category = folder
                            .and_then(Path::file_name)
                            .map(|f| f.to_string_lossy().into_owned())
                            .or_else(|| described.features.first().cloned());
                        let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned());
                        (described.name.or(stem), category, Some(file.to_path_buf()))
                    }
                };
                let at = match place {
                    None => Found::Plugin { key: described.key },
                    Some(path) => Found::File {
                        path,
                        key: described.key,
                    },
                };
                let preset = Preset {
                    id: at.id(),
                    name: name.unwrap_or_else(|| "Untitled".into()),
                    category,
                };
                found.push((preset, at));
            }
        };
        if plugin {
            look(&mut provider, None);
        }
        for place in &places {
            let mut list = Vec::new();
            files(place, &extensions, &mut list);
            for file in &list {
                look(&mut provider, Some((file, place)));
            }
        }
    }
    found
}
