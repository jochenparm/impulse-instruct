//! Where a run's evidence goes: `target/acceptance/<UTC stamp>/`, one folder
//! per scenario, and `report.md` with a row per scenario.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// This run's folder; every scenario of one test process shares it.
pub fn run_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(dir) = std::env::var_os("KM_ACCEPTANCE_RUN_DIR") {
            return PathBuf::from(dir);
        }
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

/// The artifact name assigned by the launcher or, under Cargo, the test thread.
pub fn scenario_name() -> String {
    if let Ok(name) = std::env::var("KM_ACCEPTANCE_CASE_ID") {
        return name;
    }
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("unnamed");
    name.rsplit("::").next().unwrap_or(name).to_owned()
}

/// `ci`, `local` or `billed`, from the scenario's name.
pub fn tier(scenario: &str) -> &str {
    scenario.split('_').next().unwrap_or(scenario)
}

/// What the session spent, from the Producer panel's line (`... $0.012
/// of $0.50`).
pub fn spent_usd(line: &str) -> Option<f64> {
    let (_, rest) = line.split_once('$')?;
    rest.split_once(" of $")?.0.parse().ok()
}

/// One row of `report.md`, under a header the first row writes.
pub fn row(scenario: &str, passed: bool, seconds: f64, spent: Option<f64>) -> String {
    let result = if passed { "passed" } else { "FAILED" };
    let spent = spent.map_or("?".into(), |usd| format!("${usd:.3}"));
    format!(
        "| {scenario} | {} | {result} | {seconds:.1} | {spent} |\n",
        tier(scenario)
    )
}

pub fn append(scenario: &str, passed: bool, seconds: f64, spent: Option<f64>) {
    let path = run_dir().join("report.md");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("report.md");
    file.lock().expect("lock the shared report");
    if file.metadata().expect("report metadata").len() == 0 {
        let _ = file
            .write_all(b"| Scenario | Tier | Result | Seconds | Spend |\n|---|---|---|---|---|\n");
    }
    let _ = file.write_all(row(scenario, passed, seconds, spent).as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_names_the_tier_and_the_result() {
        assert_eq!(
            row("ci_01_sound", true, 12.345, Some(0.0)),
            "| ci_01_sound | ci | passed | 12.3 | $0.000 |\n"
        );
        assert_eq!(
            row("billed_05_producer", false, 3.0, None),
            "| billed_05_producer | billed | FAILED | 3.0 | ? |\n"
        );
    }

    #[test]
    fn the_spend_is_read_from_the_panel_line() {
        assert_eq!(spent_usd("gpt-6.1-terra, $0.012 of $0.50"), Some(0.012));
        assert_eq!(spent_usd("$0.000 of $0.50"), Some(0.0));
        assert_eq!(
            spent_usd("script is working ... $0.000 of $0.50"),
            Some(0.0)
        );
        assert_eq!(spent_usd("Track 1"), None);
        assert_eq!(spent_usd("costs $3"), None);
    }
}
