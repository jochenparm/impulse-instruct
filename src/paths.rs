//! Where Kapellmeister keeps its files: one folder, `~/.kapellmeister/`
//! (or `$KAPELLMEISTER_HOME`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The data folder; created on first use by whoever writes into it.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("KAPELLMEISTER_HOME") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    home.join(".kapellmeister")
}

/// The plugin helper: `$KM_HOST`, else `km-host` beside the app's binary,
/// else one folder up (where cargo puts binaries for test executables).
pub fn km_host() -> PathBuf {
    if let Some(path) = std::env::var_os("KM_HOST") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().unwrap_or(std::path::Path::new("."));
    let beside = dir.join("km-host");
    if beside.exists() {
        return beside;
    }
    dir.parent()
        .map(|up| up.join("km-host"))
        .filter(|p| p.exists())
        .unwrap_or(beside)
}

pub(crate) struct SettingsLock(std::fs::File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        // A fork can keep the open file description alive after this edit.
        if let Err(why) = self.0.unlock() {
            log::warn!("Could not release settings lock: {why}");
        }
    }
}

pub(crate) fn lock_file(path: &Path) -> Result<SettingsLock, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.try_lock()
        .map_err(|e| format!("Could not lock {}: {e}", path.display()))?;
    Ok(SettingsLock(file))
}

/// Serialize preference edits across windows. The directory survives atomic file replacement.
pub(crate) fn lock_settings(dir: &Path) -> Result<SettingsLock, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    lock_file(dir)
}

/// Publish the complete file atomically. An existing destination is preserved unless replacement is requested.
pub(crate) fn write_file(path: &Path, bytes: &[u8], replace: bool) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".kapellmeister-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::File::create_new(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        if replace {
            std::fs::rename(&temp, path)
        } else {
            std::fs::hard_link(&temp, path)
        }
    })();
    if !replace || result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

#[test]
fn settings_unlock_even_if_a_child_inherited_the_file() {
    let dir = std::env::temp_dir().join(format!("km-settings-lock-{}", std::process::id()));
    let lock = lock_settings(&dir).unwrap();
    // Like fork, try_clone keeps the same open file description alive.
    let _inherited = lock.0.try_clone().unwrap();
    assert!(lock_settings(&dir).is_err());
    drop(lock);
    lock_settings(&dir).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
