//! The plugins this machine has: found in the usual folders, described by
//! `km-host scan` (one process per file, so a crashing plugin takes down
//! only its scan), cached between runs, and blocked when a scan fails until
//! the file changes.
//!
//! A plugin is named by its key, `<format>:<id>`; commands refer to plugins
//! only by keys the registry holds.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use km_ipc::wire::{Format, PluginDesc};
use serde::{Deserialize, Serialize};

/// How long one file's scan may take.
const SCAN_TIMEOUT: Duration = Duration::from_secs(30);
const CACHE_FILE: &str = "plugins.json";
const DESCRIPTOR_VERSION: u32 = 1;

/// One plugin the registry knows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub format: Format,
    pub path: PathBuf,
    pub desc: PluginDesc,
}

/// The shared list of plugins; replaced whole when a scan finishes.
#[derive(Clone, Default)]
pub struct Registry {
    list: Arc<RwLock<Arc<Vec<Entry>>>>,
}

impl Registry {
    pub fn with(entries: Vec<Entry>) -> Registry {
        let registry = Registry::default();
        registry.set(entries);
        registry
    }

    pub fn list(&self) -> Arc<Vec<Entry>> {
        self.list.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn get(&self, key: &str) -> Option<Entry> {
        self.list().iter().find(|e| e.key == key).cloned()
    }

    pub fn set(&self, entries: Vec<Entry>) {
        *self.list.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(entries);
    }
}

/// A scan of the plugin folders that the window and the API share: one at
/// a time, and asking while one runs waits for that one.
#[derive(Clone, Default)]
pub struct Rescan(Arc<(Mutex<Scanning>, Condvar)>);

/// Whether a scan runs, and how the last one went: how many plugins there
/// were, or why it failed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scanning {
    pub running: bool,
    pub last: Option<Result<usize, String>>,
}

/// Ends a scan when dropped, also when the scan panicked.
struct Ending<'a> {
    rescan: &'a Rescan,
    outcome: Result<usize, String>,
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        let (state, changed) = &*self.rescan.0;
        let mut now = lock(state);
        now.running = false;
        now.last = Some(self.outcome.clone());
        changed.notify_all();
    }
}

fn lock(state: &Mutex<Scanning>) -> MutexGuard<'_, Scanning> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Rescan {
    /// Scan with `scan` and put what it finds into `registry`, unless a
    /// scan runs already: then wait for that one.  How many plugins there
    /// are.
    pub fn run(
        &self,
        registry: &Registry,
        scan: impl FnOnce() -> Result<Vec<Entry>, String>,
    ) -> Result<usize, String> {
        let (state, changed) = &*self.0;
        let mut now = lock(state);
        if now.running {
            let ended = changed.wait_while(now, |s| s.running);
            let ended = ended.unwrap_or_else(PoisonError::into_inner);
            return ended.last.clone().unwrap_or(Err("no scan ended".into()));
        }
        now.running = true;
        drop(now);
        let mut ending = Ending {
            rescan: self,
            outcome: Err("the scan failed".into()),
        };
        ending.outcome = scan().map(|entries| {
            let found = entries.len();
            registry.set(entries);
            found
        });
        ending.outcome.clone()
    }

    /// [`run`](Self::run) with [`refresh`], on a thread of its own: for the
    /// window, which follows it with [`status`](Self::status).  `false` when
    /// a scan runs already.
    pub fn start(&self, registry: Registry, helper: PathBuf, data_dir: PathBuf) -> bool {
        if self.status().running {
            return false;
        }
        let rescan = self.clone();
        let scan = move || drop(rescan.run(&registry, || refresh(&helper, &data_dir)));
        std::thread::Builder::new()
            .name("rescan".into())
            .spawn(scan)
            .is_ok()
    }

    pub fn status(&self) -> Scanning {
        lock(&self.0.0).clone()
    }
}

pub fn format_name(format: Format) -> &'static str {
    match format {
        Format::Clap => "clap",
        Format::Vst3 => "vst3",
        Format::Lv2 => "lv2",
    }
}

/// The key of plugin `id` in `format`.
pub fn key(format: Format, id: &str) -> String {
    format!("{}:{id}", format_name(format))
}

/// The folders plugins of each format are looked for in: the user's own,
/// then the system's, then any listed in `CLAP_PATH` / `VST3_PATH` /
/// `LV2_PATH`.
pub fn search_dirs(home: &Path, env: impl Fn(&str) -> Option<String>) -> Vec<(Format, PathBuf)> {
    let mut dirs = Vec::new();
    for (format, name, var) in [
        (Format::Clap, "clap", "CLAP_PATH"),
        (Format::Vst3, "vst3", "VST3_PATH"),
        (Format::Lv2, "lv2", "LV2_PATH"),
    ] {
        dirs.push((format, home.join(format!(".{name}"))));
        for root in ["/usr/lib", "/usr/local/lib"] {
            dirs.push((format, Path::new(root).join(name)));
        }
        for extra in env(var).iter().flat_map(|v| v.split(':')) {
            if !extra.is_empty() {
                dirs.push((format, PathBuf::from(extra)));
            }
        }
    }
    dirs.dedup();
    dirs
}

/// A plugin file or bundle found on disk and its modification time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub format: Format,
    pub path: PathBuf,
    /// Seconds since the epoch.
    pub mtime: u64,
}

/// The plugin files and bundles directly inside `dirs`.
pub fn find(dirs: &[(Format, PathBuf)]) -> Vec<Found> {
    let mut found = Vec::new();
    for (format, dir) in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some(format_name(*format)) {
                continue;
            }
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            found.push(Found {
                format: *format,
                path,
                mtime,
            });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.dedup_by(|a, b| a.path == b.path);
    found
}

/// What the last scans found, kept in the data folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cache {
    pub files: Vec<Scanned>,
    pub blocked: Vec<Blocked>,
}

#[derive(Serialize, Deserialize)]
struct StoredCache {
    #[serde(default)]
    descriptor_version: u32,
    #[serde(flatten)]
    cache: Cache,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scanned {
    pub file: Found,
    pub plugins: Vec<PluginDesc>,
}

/// A file whose scan crashed, hung or failed: skipped until it changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Blocked {
    pub file: Found,
    pub reason: String,
}

/// Split `found` into what the cache already knows (still unchanged) and
/// what needs a scan.  Blocked files stay blocked until they change.
pub fn plan(cache: &Cache, found: &[Found]) -> (Cache, Vec<Found>) {
    let mut keep = Cache::default();
    let mut scan = Vec::new();
    for file in found {
        if let Some(known) = cache.files.iter().find(|s| s.file == *file) {
            keep.files.push(known.clone());
        } else if let Some(blocked) = cache.blocked.iter().find(|b| b.file == *file) {
            keep.blocked.push(blocked.clone());
        } else {
            scan.push(file.clone());
        }
    }
    (keep, scan)
}

/// Every plugin of the scanned files, as registry entries.
pub fn entries(cache: &Cache) -> Vec<Entry> {
    let mut entries: Vec<Entry> = cache
        .files
        .iter()
        .flat_map(|s| {
            s.plugins.iter().map(|desc| Entry {
                key: key(s.file.format, &desc.id),
                format: s.file.format,
                path: s.file.path.clone(),
                desc: desc.clone(),
            })
        })
        .collect();
    entries.sort_by(|a, b| a.desc.name.cmp(&b.desc.name).then(a.key.cmp(&b.key)));
    entries.dedup_by(|a, b| a.key == b.key);
    entries
}

/// Describe the plugins in one file with `helper scan`, killing it after
/// `timeout`.  Its output is read while it runs: a plugin that logs a lot
/// must not fill the pipe and stall.
pub fn scan_file(
    helper: &Path,
    file: &Found,
    timeout: Duration,
) -> Result<Vec<PluginDesc>, String> {
    use std::io::Read;
    let mut child = Command::new(helper)
        .arg("scan")
        .arg(format_name(file.format))
        .arg(&file.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", helper.display()))?;
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.as_mut().map(|s| s.read_to_end(&mut bytes));
        bytes
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.as_mut().map(|s| s.read_to_string(&mut text));
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("the scan took longer than {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e.to_string()),
        }
    };
    let (stdout, stderr) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let status = status?;
    if !status.success() {
        let why = stderr.lines().last().unwrap_or("").trim();
        return Err(format!("the scan failed ({status}): {why}"));
    }
    serde_json::from_slice(&stdout).map_err(|e| format!("unreadable scan result: {e}"))
}

/// The formats `helper` was built with (LV2 is a cargo feature).
pub fn helper_formats(helper: &Path) -> Result<Vec<Format>, String> {
    let out = Command::new(helper)
        .arg("formats")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot start {}: {e}", helper.display()))?;
    if !out.status.success() {
        return Err(format!(
            "{} formats failed ({})",
            helper.display(),
            out.status
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("unreadable formats: {e}"))
}

/// The cached registry in `data_dir`, without scanning anything.
pub fn cached(data_dir: &Path) -> Vec<Entry> {
    entries(&read_cache(data_dir))
}

fn read_cache(data_dir: &Path) -> Cache {
    std::fs::read(data_dir.join(CACHE_FILE))
        .ok()
        .and_then(|bytes| decode_cache(&bytes))
        .unwrap_or_default()
}

fn decode_cache(bytes: &[u8]) -> Option<Cache> {
    let mut stored: StoredCache = serde_json::from_slice(bytes).ok()?;
    // Older scans mistook MIDI effects for instruments. Refresh the
    // descriptors once, keeping the blocklist across the upgrade.
    if stored.descriptor_version != DESCRIPTOR_VERSION {
        stored.cache.files.clear();
    }
    Some(stored.cache)
}

const FOLDERS_FILE: &str = "plugin-folders.json";

pub(crate) fn extra_folders(data_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let path = data_dir.join(FOLDERS_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Studio's extra folders can contain any of the three formats.
pub(crate) fn edit_folder(data_dir: &Path, path: &Path, add: bool) -> Result<(), String> {
    let path = if add {
        if !path.is_absolute() || !path.is_dir() {
            return Err("Enter the full path of a plugin folder".into());
        }
        path.canonicalize().map_err(|e| e.to_string())?
    } else {
        path.to_owned()
    };
    let _lock = crate::paths::lock_settings(data_dir)?;
    let mut extra = extra_folders(data_dir)?;
    if add {
        if !extra.contains(&path) {
            extra.push(path);
        }
    } else {
        extra.retain(|d| d != &path);
    }
    let bytes = serde_json::to_vec_pretty(&extra).map_err(|e| e.to_string())?;
    crate::paths::write_file(&data_dir.join(FOLDERS_FILE), &bytes, true).map_err(|e| e.to_string())
}

pub(crate) fn folders(extra: &[PathBuf]) -> Vec<(Format, PathBuf)> {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let mut folders = search_dirs(&home, |var| std::env::var(var).ok());
    for path in extra {
        for format in [Format::Clap, Format::Vst3, Format::Lv2] {
            folders.push((format, path.clone()));
        }
    }
    folders
}

pub(crate) fn last_scan(data_dir: &Path) -> (Vec<Blocked>, Option<std::time::SystemTime>) {
    let modified = std::fs::metadata(data_dir.join(CACHE_FILE))
        .and_then(|m| m.modified())
        .ok();
    (read_cache(data_dir).blocked, modified)
}

/// Scan what changed since the cache in `data_dir` was written, keep the
/// rest, write the cache back, and return the registry entries.  Formats
/// the helper was not built with are left out, not blocked.
pub fn refresh(helper: &Path, data_dir: &Path) -> Result<Vec<Entry>, String> {
    let formats = helper_formats(helper)?;
    let path = data_dir.join(CACHE_FILE);
    let cache = read_cache(data_dir);
    let mut found = find(&folders(&extra_folders(data_dir)?));
    found.retain(|f| formats.contains(&f.format));
    let (mut cache, to_scan) = plan(&cache, &found);
    for file in to_scan {
        match scan_file(helper, &file, SCAN_TIMEOUT) {
            Ok(plugins) => {
                // LV2 folders hold specification bundles without plugins.
                let level = match plugins.len() {
                    0 => log::Level::Debug,
                    _ => log::Level::Info,
                };
                log::log!(
                    level,
                    "plugins: {} has {} plugin(s)",
                    file.path.display(),
                    plugins.len()
                );
                cache.files.push(Scanned { file, plugins });
            }
            Err(reason) => {
                log::warn!("plugins: blocked {}: {reason}", file.path.display());
                cache.blocked.push(Blocked { file, reason });
            }
        }
    }
    let stored = StoredCache {
        descriptor_version: DESCRIPTOR_VERSION,
        cache,
    };
    if std::fs::create_dir_all(data_dir).is_ok()
        && let Ok(json) = serde_json::to_vec_pretty(&stored)
        && let Err(e) = std::fs::write(&path, json)
    {
        log::warn!("plugins: cannot write {}: {e}", path.display());
    }
    Ok(entries(&stored.cache))
}

#[test]
fn pre_midi_effect_descriptors_are_rescanned_without_retrying_blocked_plugins() {
    let found = |path: &str| Found {
        format: Format::Clap,
        path: path.into(),
        mtime: 1,
    };
    let octave = found("/plugins/octave.clap");
    let blocked = found("/plugins/blocked.clap");
    let cache = Cache {
        files: vec![Scanned {
            file: octave.clone(),
            plugins: vec![PluginDesc {
                is_midi_effect: true,
                ..PluginDesc::default()
            }],
        }],
        blocked: vec![Blocked {
            file: blocked.clone(),
            reason: "crash".into(),
        }],
    };
    let mut legacy = serde_json::to_value(&cache).unwrap();
    legacy["files"][0]["plugins"][0]
        .as_object_mut()
        .unwrap()
        .remove("is_midi_effect");
    let old = decode_cache(&serde_json::to_vec(&legacy).unwrap()).unwrap();
    let (keep, scan) = plan(&old, &[octave.clone(), blocked]);
    assert_eq!(scan, [octave]);
    assert_eq!(keep.blocked, cache.blocked);
    let stored = StoredCache {
        descriptor_version: DESCRIPTOR_VERSION,
        cache,
    };
    let current = decode_cache(&serde_json::to_vec(&stored).unwrap()).unwrap();
    assert_eq!(current, stored.cache);
}

#[test]
fn studio_folders_scan_each_plugin_once_and_preserve_unreadable_preferences() {
    let dir = std::env::temp_dir().join(format!("km-extra-plugins-{}", std::process::id()));
    let plugin_dir = dir.join("plugins");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    for file in ["voice.clap", "room.vst3", "piano.lv2", "readme.txt"] {
        std::fs::write(plugin_dir.join(file), []).unwrap();
    }
    assert!(edit_folder(&dir, Path::new("relative"), true).is_err());
    edit_folder(&dir, &plugin_dir, true).unwrap();
    edit_folder(&dir, &plugin_dir, true).unwrap();
    let extra = extra_folders(&dir).unwrap();
    assert_eq!(extra, std::slice::from_ref(&plugin_dir));
    let mut dirs = folders(&extra);
    dirs.retain(|(_, folder)| folder == &plugin_dir);
    dirs.push((Format::Clap, plugin_dir.clone()));
    assert_eq!(find(&dirs).len(), 3);
    let held = std::fs::File::open(&dir).unwrap();
    held.try_lock().unwrap();
    assert!(edit_folder(&dir, &plugin_dir, false).is_err());
    assert_eq!(extra_folders(&dir).unwrap(), extra);
    held.unlock().unwrap();
    edit_folder(&dir, &plugin_dir, false).unwrap();
    assert!(extra_folders(&dir).unwrap().is_empty());
    let file = dir.join(FOLDERS_FILE);
    std::fs::write(&file, b"?").unwrap();
    assert!(edit_folder(&dir, &plugin_dir, true).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"?");
    std::fs::remove_dir_all(&dir).unwrap();
}
