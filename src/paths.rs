//! Where Kapellmeister keeps its files: one folder, `~/.kapellmeister/`
//! (or `$KAPELLMEISTER_HOME`).

use std::path::PathBuf;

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
