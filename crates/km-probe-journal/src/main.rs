//! `km-probe-journal`: measure a git-backed project journal against a
//! two-hour seeded jam with real Surge XT plugin states and 128-frame audio.

mod audio;
mod git;
mod jam;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kapellmeister::projects::folder::Files;

use crate::audio::{ProbePaths, measure_live_audio};
use crate::git::{
    CommitMeta, FsyncMode, commit_step, init, load_commit, load_worktree, measure_repo, run_gc,
};
use crate::jam::{ChangeKind, LandedStep, capture_plugin_states, replay_jam};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Create a fresh exclusive child under `parent` so existing files inside
    /// `parent` (for example `$HOME/.cache`) are never removed.
    fn new_under(parent: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let child = parent.join(format!(
            "km-probe-journal-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir(&child)
            .map_err(|e| format!("create scratch {}: {e}", child.display()))?;
        Ok(Self { path: child })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct Options {
    helper: PathBuf,
    plugin: PathBuf,
    steps: usize,
    fsync_steps: usize,
    audio_seconds: u64,
    skip_audio: bool,
    work_dir: PathBuf,
}

fn default_surge() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".clap/Surge XT.clap")
}

fn parse(args: &[String]) -> Result<Options, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut o = Options {
        helper: exe.with_file_name("km-host"),
        plugin: default_surge(),
        steps: 2880,
        fsync_steps: 240,
        audio_seconds: 20,
        skip_audio: false,
        work_dir: std::env::temp_dir(),
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--helper" => o.helper = it.next().ok_or("--helper needs a path")?.into(),
            "--plugin" => o.plugin = it.next().ok_or("--plugin needs a path")?.into(),
            "--steps" => {
                o.steps = it
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("--steps needs a number")?;
            }
            "--fsync-steps" => {
                o.fsync_steps = it
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("--fsync-steps needs a number")?;
            }
            "--audio-seconds" => {
                o.audio_seconds = it
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("--audio-seconds needs a number")?;
            }
            "--skip-audio" => o.skip_audio = true,
            "--work-dir" => o.work_dir = it.next().ok_or("--work-dir needs a path")?.into(),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if o.steps < 2005 {
        return Err("--steps must be at least 2005 so HEAD~2000 exists".into());
    }
    if !o.plugin.exists() {
        return Err(format!("missing plugin {}", o.plugin.display()));
    }
    if !o.helper.exists() {
        return Err(format!("missing helper {}", o.helper.display()));
    }
    Ok(o)
}

fn percentile_ms(sorted_ns: &[u64], p: f64) -> f64 {
    if sorted_ns.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted_ns.len() as f64).ceil() as usize;
    sorted_ns[rank.clamp(1, sorted_ns.len()) - 1] as f64 / 1_000_000.0
}

fn summarize_ns(samples: &[u64]) -> (f64, f64, f64) {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let max = sorted.last().copied().unwrap_or(0) as f64 / 1_000_000.0;
    (
        percentile_ms(&sorted, 0.5),
        percentile_ms(&sorted, 0.99),
        max,
    )
}

struct CommitSamples {
    by_kind: BTreeMap<ChangeKind, Vec<u64>>,
    all: Vec<u64>,
}

fn replay_fsync_slice(
    base_dir: &Path,
    steps: &[LandedStep],
    mode: FsyncMode,
) -> Result<CommitSamples, String> {
    let repo = base_dir.join(format!("fsync-{}", mode.name()));
    let _ = std::fs::remove_dir_all(&repo);
    init(&repo)?;
    let mut prev = Files::new();
    let mut parent: Option<String> = None;
    let mut by_kind: BTreeMap<ChangeKind, Vec<u64>> = BTreeMap::new();
    let mut all = Vec::with_capacity(steps.len());
    for step in steps {
        let (oid, dt) = commit_step(
            &repo,
            &mut prev,
            &step.files,
            parent.as_deref(),
            CommitMeta {
                name: &step.author_name,
                email: &step.author_email,
                timestamp: step.timestamp,
                message: &step.message,
                tag: step.tag.as_deref(),
            },
            mode,
        )?;
        let ns = dt.as_nanos() as u64;
        by_kind.entry(step.kind).or_default().push(ns);
        all.push(ns);
        parent = Some(oid);
    }
    let _ = std::fs::remove_dir_all(&repo);
    Ok(CommitSamples { by_kind, all })
}

fn run(opts: &Options) -> Result<(), String> {
    let scratch = ScratchDir::new_under(&opts.work_dir)?;
    let root = scratch.path();

    let (plugin_key, blobs) = capture_plugin_states(&opts.helper, &opts.plugin, 12)?;
    let distinct_blobs = blobs
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    println!(
        "Plugin: {} ({plugin_key}), {} captured states ({} distinct), {}..{} bytes",
        opts.plugin.display(),
        blobs.len(),
        distinct_blobs,
        blobs.iter().map(Vec::len).min().unwrap_or(0),
        blobs.iter().map(Vec::len).max().unwrap_or(0),
    );

    let steps = replay_jam(&plugin_key, &blobs, opts.steps)?;
    println!("Replayed {} jam steps in memory.", steps.len());

    println!(
        "\n=== Commit latency (ms) by fsync mode and kind ({} steps) ===",
        opts.fsync_steps
    );
    println!("mode       kind        count    p50_ms    p99_ms    max_ms");
    let slice = &steps[..opts.fsync_steps.min(steps.len())];
    for mode in FsyncMode::ALL {
        let samples = replay_fsync_slice(root, slice, mode)?;
        for kind in ChangeKind::ALL {
            let group = samples.by_kind.get(&kind).map(Vec::as_slice).unwrap_or(&[]);
            let (p50, p99, max) = summarize_ns(group);
            println!(
                "{:<10} {:<10} {:>6} {:>9.2} {:>9.2} {:>9.2}",
                mode.name(),
                kind.name(),
                group.len(),
                p50,
                p99,
                max
            );
        }
        let (p50, p99, max) = summarize_ns(&samples.all);
        println!(
            "{:<10} {:<10} {:>6} {:>9.2} {:>9.2} {:>9.2}",
            mode.name(),
            "all",
            samples.all.len(),
            p50,
            p99,
            max
        );
    }

    let jam_repo = root.join("two-hour-jam");
    init(&jam_repo)?;
    let mut prev = Files::new();
    let mut parent: Option<String> = None;
    let mut jam_by_kind: BTreeMap<ChangeKind, Vec<u64>> = BTreeMap::new();
    let mut jam_all = Vec::with_capacity(steps.len());
    let quarter = steps.len() / 4;

    println!(
        "\n=== Two-hour jam ({} commits, default fsync) ===",
        steps.len()
    );
    println!("sim_min  commits   work_kib   git_kib  loose_objs  loose_kib  in_pack  pack_kib");
    for (i, step) in steps.iter().enumerate() {
        let (oid, dt) = commit_step(
            &jam_repo,
            &mut prev,
            &step.files,
            parent.as_deref(),
            CommitMeta {
                name: &step.author_name,
                email: &step.author_email,
                timestamp: step.timestamp,
                message: &step.message,
                tag: step.tag.as_deref(),
            },
            FsyncMode::Default,
        )?;
        let ns = dt.as_nanos() as u64;
        jam_by_kind.entry(step.kind).or_default().push(ns);
        jam_all.push(ns);
        parent = Some(oid);

        let n = i + 1;
        if n == 1 || n == quarter || n == 2 * quarter || n == 3 * quarter || n == steps.len() {
            let mins = if n == 1 {
                0
            } else {
                (n * 120 + steps.len() / 2) / steps.len()
            };
            let st = measure_repo(&jam_repo)?;
            println!(
                "{mins:>7}  {n:>7} {:>10.1} {:>9.1} {:>11} {:>10} {:>8} {:>9}",
                st.work_bytes as f64 / 1024.0,
                st.git_bytes as f64 / 1024.0,
                st.loose_count,
                st.loose_kib,
                st.pack_count,
                st.pack_kib
            );
        }
    }

    println!("\n=== Full two-hour commit latency (ms, default fsync) ===");
    println!("kind        count    p50_ms    p99_ms    max_ms");
    for kind in ChangeKind::ALL {
        let samples = jam_by_kind.get(&kind).map(Vec::as_slice).unwrap_or(&[]);
        let (p50, p99, max) = summarize_ns(samples);
        println!(
            "{:<10} {:>6} {:>9.2} {:>9.2} {:>9.2}",
            kind.name(),
            samples.len(),
            p50,
            p99,
            max
        );
    }
    let (p50, p99, max) = summarize_ns(&jam_all);
    println!(
        "{:<10} {:>6} {:>9.2} {:>9.2} {:>9.2}",
        "all",
        jam_all.len(),
        p50,
        p99,
        max
    );

    let (wt_before, _) = load_worktree(&jam_repo)?;
    let (head_before, head_c) = load_commit(&jam_repo, "HEAD")?;
    let (back_before, back_c) = load_commit(&jam_repo, "HEAD~2000")?;
    assert_ne!(head_c.project, back_c.project);

    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let gc_dt = if opts.skip_audio {
        run_gc(&jam_repo)?
    } else {
        let live = measure_live_audio(
            ProbePaths {
                helper: &opts.helper,
                plugin: &opts.plugin,
                live_repo: &root.join("live-audio-repo"),
                gc_repo: &jam_repo,
            },
            &steps,
            FsyncMode::Default,
            opts.audio_seconds,
        )?;
        println!("\n=== Live 128-frame Surge XT audio (5 commits/s) ===");
        println!(
            "driver_rt={} helper_rt={} driver_cpus={:?} worker_cpus_count={} scratch={}",
            live.driver_realtime,
            live.helper_realtime,
            live.driver_cpus,
            live.worker_cpus.len(),
            root.display(),
        );
        for (phase, rep) in [
            ("before", &live.before),
            ("during_5ps", &live.during),
            ("during_gc", &live.during_gc),
            ("after", &live.after),
            ("commit_overlap", &live.commit_overlap),
            ("gc_overlap", &live.gc_overlap),
        ] {
            let late_pct = if rep.scheduled_slots > 0 {
                rep.total_late() as f64 * 100.0 / rep.scheduled_slots as f64
            } else {
                0.0
            };
            println!(
                "{phase:<14} slots={:>5} exec={:>5} dur_ms={:>7.1} late={} ({:.3}%: sched_skip={}, busy_skip={}, helper={}, wake={}) over_p50={:>5.1}us over_p99={:>5.1}us over_max={:>6.1}us wake_p99={:>5.1}us wake_max={:>6.1}us signal={}",
                rep.scheduled_slots,
                rep.executed_cycles,
                rep.duration_ms,
                rep.total_late(),
                late_pct,
                rep.sched_skips,
                rep.busy_skips,
                rep.helper_timeouts,
                rep.wake_late_cycles,
                rep.over_p50_us,
                rep.over_p99_us,
                rep.over_max_us,
                rep.wake_p99_us,
                rep.wake_max_us,
                rep.signal
            );
        }
        println!(
            "background_commits_landed={} commit_exposure_ms={:.1} | bg_gc_ms={:.1} gc_exposure_ms={:.1}",
            live.commits_landed, live.commit_exposure_ms, live.gc_ms, live.gc_exposure_ms
        );
        Duration::from_secs_f64(live.gc_ms / 1000.0)
    };

    let after_gc = measure_repo(&jam_repo)?;
    let (head_after, _) = load_commit(&jam_repo, "HEAD")?;
    let (back_after, _) = load_commit(&jam_repo, "HEAD~2000")?;

    println!("\n=== GC & load times ===");
    println!(
        "git gc: {:.1} ms | after gc: git_kib={:.1}, loose_objs={}, in_pack={}, pack_kib={}",
        ms(gc_dt),
        after_gc.git_bytes as f64 / 1024.0,
        after_gc.loose_count,
        after_gc.pack_count,
        after_gc.pack_kib
    );
    println!(
        "load worktree: {:.2} ms | load HEAD (pre/post gc): {:.2} / {:.2} ms | load HEAD~2000 (pre/post gc): {:.2} / {:.2} ms",
        ms(wt_before),
        ms(head_before),
        ms(head_after),
        ms(back_before),
        ms(back_after),
    );

    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args).and_then(|o| run(&o)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("km-probe-journal: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_computes_percentiles_in_ms() {
        let samples: Vec<u64> = (1..=100).map(|i| i * 1_000_000).collect();
        let (p50, p99, max) = summarize_ns(&samples);
        assert_eq!((p50, p99, max), (50.0, 99.0, 100.0));
    }

    #[test]
    fn scratch_dir_preserves_existing_parent_files() {
        let parent =
            std::env::temp_dir().join(format!("km-probe-journal-sentinel-{}", std::process::id()));
        std::fs::create_dir_all(&parent).unwrap();
        let sentinel = parent.join("sentinel.txt");
        std::fs::write(&sentinel, "keep-me").unwrap();

        let child_path = {
            let scratch = ScratchDir::new_under(&parent).unwrap();
            assert!(scratch.path().starts_with(&parent));
            assert!(scratch.path().exists());
            assert!(sentinel.exists());
            scratch.path().to_path_buf()
        };

        assert!(!child_path.exists());
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "keep-me");
        let _ = std::fs::remove_dir_all(&parent);
    }
}
