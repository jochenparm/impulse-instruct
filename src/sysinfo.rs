// ─── sysinfo.rs ──────────────────────────────────────────────────────────────
// Background system info poller: RAM usage.
// Runs in its own thread, updates shared state every few seconds.

use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
pub struct SysInfo {
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
}

/// Spawn a background thread that polls system info every `interval_secs`
/// and writes the result into `shared`. Errors are silently ignored —
/// the struct stays at its default zero values on unsupported systems.
pub fn spawn_poller(shared: Arc<Mutex<SysInfo>>, interval_secs: u64) {
    std::thread::Builder::new()
        .name("sysinfo".into())
        .spawn(move || {
            loop {
                let info = poll_once();
                if let Ok(mut guard) = shared.lock() {
                    *guard = info;
                }
                std::thread::sleep(Duration::from_secs(interval_secs));
            }
        })
        .ok();
}

fn poll_once() -> SysInfo {
    let mut info = SysInfo::default();

    // ── RAM from /proc/meminfo ────────────────────────────────────────────────
    if let Ok(contents) = std::fs::read_to_string("/proc/meminfo") {
        let mut total_kb: u64 = 0;
        let mut available_kb: u64 = 0;
        for line in contents.lines() {
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("MemTotal:") => {
                    total_kb = parts.next().unwrap_or("0").parse().unwrap_or(0);
                }
                Some("MemAvailable:") => {
                    available_kb = parts.next().unwrap_or("0").parse().unwrap_or(0);
                }
                _ => {}
            }
        }
        info.ram_total_mb = total_kb / 1024;
        info.ram_used_mb = info.ram_total_mb.saturating_sub(available_kb / 1024);
    }

    info
}

/// Format MB as "X.XG" if ≥ 1024, else "XXXXXM".
pub fn fmt_mb(mb: u64) -> String {
    if mb >= 1024 {
        format!("{:.1}G", mb as f64 / 1024.0)
    } else {
        format!("{}M", mb)
    }
}
