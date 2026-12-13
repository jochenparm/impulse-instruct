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

/// Serialize preference edits across windows. The directory survives atomic file replacement.
pub(crate) fn lock_settings(dir: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let directory = std::fs::File::open(dir).map_err(|e| e.to_string())?;
    directory
        .try_lock()
        .map_err(|e| format!("Could not lock settings: {e}"))?;
    Ok(directory)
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
