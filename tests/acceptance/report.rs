//! Where a run's evidence goes: `target/acceptance/<UTC stamp>/`, one folder
//! per scenario, and `report.md` with a row per scenario.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// This run's folder; every scenario of one test process shares it.
pub fn run_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let stamp = std::process::Command::new("date")
            .args(["-u", "+%Y%m%dT%H%M%SZ"])
            .output()
            .expect("date runs");
        let stamp = String::from_utf8_lossy(&stamp.stdout).trim().to_owned();
        let target = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .parent()
            .expect("the target folder");
        let dir = target.join("acceptance").join(stamp);
        std::fs::create_dir_all(&dir).expect("the run folder");
        dir
    })
}

/// The running scenario's name (libtest names the thread after the test).
pub fn scenario_name() -> String {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("unnamed");
    name.rsplit("::").next().unwrap_or(name).to_owned()
}

/// `ci`, `local` or `billed`, from the scenario's name.
pub fn tier(scenario: &str) -> &str {
    scenario.split('_').next().unwrap_or(scenario)
}

/// One row of `report.md`, under a header the first row writes.
pub fn row(scenario: &str, passed: bool, seconds: f64) -> String {
    let result = if passed { "passed" } else { "FAILED" };
    format!(
        "| {scenario} | {} | {result} | {seconds:.1} |\n",
        tier(scenario)
    )
}

pub fn append(scenario: &str, passed: bool, seconds: f64) {
    let path = run_dir().join("report.md");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("report.md");
    if file.metadata().is_ok_and(|m| m.len() == 0) {
        let _ = file.write_all(b"| Scenario | Tier | Result | Seconds |\n|---|---|---|---|\n");
    }
    let _ = file.write_all(row(scenario, passed, seconds).as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_names_the_tier_and_the_result() {
        assert_eq!(
            row("ci_01_sound", true, 12.345),
            "| ci_01_sound | ci | passed | 12.3 |\n"
        );
        assert_eq!(
            row("billed_05_producer", false, 3.0),
            "| billed_05_producer | billed | FAILED | 3.0 |\n"
        );
    }
}
