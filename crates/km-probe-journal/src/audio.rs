//! Real-time 128-frame Surge XT audio loop on a dedicated pinned/RT thread
//! while background git commits and `git gc` run on unpinned normal threads.

use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use audio_thread_priority::promote_current_thread_to_real_time;
use kapellmeister::projects::folder::Files;
use km_ipc::client::HelperClient;
use km_ipc::handover::{finish_cycle, now_ns, start_cycle, write_events, write_transport};
use km_ipc::shm::{Chain, EV_NOTE_OFF, EV_NOTE_ON, Event, TAIL, TRANSPORT_PLAYING, Transport};
use km_ipc::wire::{Format, Reply, Request};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};

use crate::git::{CommitMeta, FsyncMode, commit_step, init, run_gc};
use crate::jam::LandedStep;

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAMES: u32 = 128;
const DEADLINE: f64 = 0.85;

#[derive(Clone, Debug, Default)]
pub struct AudioReport {
    pub scheduled_slots: usize,
    pub executed_cycles: usize,
    pub duration_ms: f64,
    pub sched_skips: usize,
    pub busy_skips: usize,
    pub helper_timeouts: usize,
    pub wake_late_cycles: usize,
    pub over_p50_us: f64,
    pub over_p99_us: f64,
    pub over_max_us: f64,
    pub wake_p99_us: f64,
    pub wake_max_us: f64,
    pub signal: bool,
}

impl AudioReport {
    /// Total disjoint missed slots and deadline-overrun cycles (`<= scheduled_slots`).
    pub fn total_late(&self) -> usize {
        self.sched_skips + self.busy_skips + self.helper_timeouts + self.wake_late_cycles
    }
}

pub struct LiveComparison {
    pub driver_realtime: bool,
    pub helper_realtime: bool,
    pub driver_cpus: Vec<usize>,
    pub worker_cpus: Vec<usize>,
    pub before: AudioReport,
    pub during: AudioReport,
    pub during_gc: AudioReport,
    pub after: AudioReport,
    pub commit_overlap: AudioReport,
    pub gc_overlap: AudioReport,
    pub commit_exposure_ms: f64,
    pub gc_exposure_ms: f64,
    pub commits_landed: usize,
    pub gc_ms: f64,
}

#[derive(Clone, Copy)]
enum DriverEvent {
    Cycle {
        span_start: Instant,
        slot_start: Instant,
        sched_skips: usize,
        busy_skips: usize,
        helper_timeout: bool,
        wake_late: bool,
        overhead_ns: u64,
        wake_ns: u64,
        signal: bool,
    },
    TrailingSkips {
        start: Instant,
        count: usize,
    },
}

enum SlotKind {
    SchedSkip,
    BusySkip,
    Executed {
        helper_timeout: bool,
        wake_late: bool,
        overhead_ns: u64,
        wake_ns: u64,
        signal: bool,
    },
}

struct GridSlot {
    start: Instant,
    end: Instant,
    kind: SlotKind,
}

fn pin_core(cpu: u16) {
    let mut set = CpuSet::new();
    set.set(usize::from(cpu));
    let _ = sched_setaffinity(None, &set);
}

fn allowed_cpus() -> Vec<usize> {
    let Ok(set) = sched_getaffinity(None) else {
        return Vec::new();
    };
    (0..CpuSet::MAX_CPU).filter(|&c| set.is_set(c)).collect()
}

fn percentile_us(sorted_ns: &[u64], p: f64) -> f64 {
    if sorted_ns.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted_ns.len() as f64).ceil() as usize;
    sorted_ns[rank.clamp(1, sorted_ns.len()) - 1] as f64 / 1000.0
}

/// Expand compact per-cycle records into fixed nominal half-open periodic grid
/// slots `[t_k, t_k + period)` so every slot partitions time without overlaps or gaps.
fn expand_slots(events: &[DriverEvent], period: Duration) -> Vec<GridSlot> {
    let mut slots = Vec::with_capacity(events.len());
    for ev in events {
        match *ev {
            DriverEvent::TrailingSkips { start, count } => {
                for i in 0..count {
                    let s = start + period * (i as u32);
                    slots.push(GridSlot {
                        start: s,
                        end: s + period,
                        kind: SlotKind::SchedSkip,
                    });
                }
            }
            DriverEvent::Cycle {
                span_start,
                slot_start,
                sched_skips,
                busy_skips,
                helper_timeout,
                wake_late,
                overhead_ns,
                wake_ns,
                signal,
            } => {
                for i in 0..sched_skips {
                    let s = span_start + period * (i as u32);
                    slots.push(GridSlot {
                        start: s,
                        end: s + period,
                        kind: SlotKind::SchedSkip,
                    });
                }
                slots.push(GridSlot {
                    start: slot_start,
                    end: slot_start + period,
                    kind: SlotKind::Executed {
                        helper_timeout,
                        wake_late,
                        overhead_ns,
                        wake_ns,
                        signal,
                    },
                });
                for j in 0..busy_skips {
                    let s = slot_start + period * ((j + 1) as u32);
                    slots.push(GridSlot {
                        start: s,
                        end: s + period,
                        kind: SlotKind::BusySkip,
                    });
                }
            }
        }
    }
    slots
}

fn summarize_slots<'a>(slots: impl Iterator<Item = &'a GridSlot>) -> AudioReport {
    let mut scheduled_slots = 0usize;
    let mut executed_cycles = 0usize;
    let mut sched_skips = 0usize;
    let mut busy_skips = 0usize;
    let mut helper_timeouts = 0usize;
    let mut wake_late_cycles = 0usize;
    let mut overhead_ns = Vec::new();
    let mut wake_ns = Vec::new();
    let mut signal = false;
    let mut min_start: Option<Instant> = None;
    let mut max_end: Option<Instant> = None;

    for slot in slots {
        scheduled_slots += 1;
        min_start = Some(min_start.map_or(slot.start, |m| m.min(slot.start)));
        max_end = Some(max_end.map_or(slot.end, |m| m.max(slot.end)));
        match slot.kind {
            SlotKind::SchedSkip => sched_skips += 1,
            SlotKind::BusySkip => busy_skips += 1,
            SlotKind::Executed {
                helper_timeout,
                wake_late,
                overhead_ns: over,
                wake_ns: wake,
                signal: sig,
            } => {
                executed_cycles += 1;
                if helper_timeout {
                    helper_timeouts += 1;
                } else {
                    overhead_ns.push(over);
                    if wake_late {
                        wake_late_cycles += 1;
                    }
                }
                wake_ns.push(wake);
                signal |= sig;
            }
        }
    }
    overhead_ns.sort_unstable();
    wake_ns.sort_unstable();
    let over_max_us = overhead_ns.last().copied().unwrap_or(0) as f64 / 1000.0;
    let wake_max_us = wake_ns.last().copied().unwrap_or(0) as f64 / 1000.0;
    let duration_ms = match (min_start, max_end) {
        (Some(a), Some(b)) => b.saturating_duration_since(a).as_secs_f64() * 1000.0,
        _ => 0.0,
    };
    AudioReport {
        scheduled_slots,
        executed_cycles,
        duration_ms,
        sched_skips,
        busy_skips,
        helper_timeouts,
        wake_late_cycles,
        over_p50_us: percentile_us(&overhead_ns, 0.5),
        over_p99_us: percentile_us(&overhead_ns, 0.99),
        over_max_us,
        wake_p99_us: percentile_us(&wake_ns, 0.99),
        wake_max_us,
        signal,
    }
}

type CommitInterval = (Instant, Instant);

struct WorkerOutput {
    cpus: Vec<usize>,
    intervals: Vec<CommitInterval>,
}

/// Half-open overlap check between `[a_start, a_end)` and any `[b_start, b_end)`.
fn overlaps_any(a_start: Instant, a_end: Instant, intervals: &[CommitInterval]) -> bool {
    intervals
        .iter()
        .any(|&(b_start, b_end)| a_start < b_end && b_start < a_end)
}

/// Count how many period ticks elapsed beyond `slot` when `now >= slot + period`.
fn skipped_periods(now: Instant, slot: Instant, period: Duration) -> usize {
    if now < slot + period {
        return 0;
    }
    let behind = now.duration_since(slot).as_nanos();
    let p = period.as_nanos().max(1);
    (behind / p) as usize
}

pub struct ProbePaths<'a> {
    pub helper: &'a Path,
    pub plugin: &'a Path,
    pub live_repo: &'a Path,
    pub gc_repo: &'a Path,
}

/// Run the Surge XT 128-frame audio driver on its own pinned, RT-promoted thread
/// while unpinned normal threads drive 5 commits/s and background `git gc`.
pub fn measure_live_audio(
    paths: ProbePaths<'_>,
    steps: &[LandedStep],
    fsync: FsyncMode,
    seconds_per_phase: u64,
) -> Result<LiveComparison, String> {
    let helper_path = paths.helper;
    let plugin_path = paths.plugin;
    let repo_dir = paths.live_repo;
    let gc_repo_dir = paths.gc_repo;
    let main_cpus = allowed_cpus();
    let cpu = main_cpus
        .iter()
        .copied()
        .find(|&c| c >= 2)
        .or_else(|| main_cpus.first().copied())
        .unwrap_or(0) as u16;

    let (chain, fd) = Chain::create().map_err(|e| e.to_string())?;
    chain.stages[0].io.store(0, Ordering::Relaxed);
    chain.stages[0].next.store(TAIL, Ordering::Relaxed);
    let chain = Arc::new(chain);

    let mut helper = HelperClient::spawn(helper_path)
        .map_err(|e| format!("starting {}: {e}", helper_path.display()))?;
    let format = match plugin_path.extension().and_then(|e| e.to_str()) {
        Some("clap") => Format::Clap,
        Some("vst3") => Format::Vst3,
        Some("lv2") => Format::Lv2,
        _ => return Err("unsupported plugin format".into()),
    };
    helper
        .request(
            Request::Load {
                format,
                path: plugin_path.to_path_buf(),
                plugin_id: String::new(),
            },
            &[],
        )
        .map_err(|e| format!("Load: {e}"))?;
    let helper_realtime = match helper
        .activate(SAMPLE_RATE, FRAMES, 0, Some(cpu), fd.as_fd())
        .map_err(|e| format!("activate: {e}"))?
    {
        Reply::Activated { realtime, .. } => realtime,
        other => return Err(format!("unexpected Activated: {other:?}")),
    };

    // Prepare the live repo and background steps BEFORE starting audio so
    // the baseline contains zero disk or Git work.
    init(repo_dir)?;
    let mut prev = Files::new();
    let (mut parent, _) = commit_step(
        repo_dir,
        &mut prev,
        &steps[0].files,
        None,
        CommitMeta {
            name: &steps[0].author_name,
            email: &steps[0].author_email,
            timestamp: steps[0].timestamp,
            message: &steps[0].message,
            tag: steps[0].tag.as_deref(),
        },
        fsync,
    )?;
    let bg_steps: Vec<(String, String, String, u64, Option<String>, Files)> = steps
        .iter()
        .skip(1)
        .take((seconds_per_phase as usize * 5).max(20))
        .map(|s| {
            (
                s.author_name.clone(),
                s.author_email.clone(),
                s.message.clone(),
                s.timestamp,
                s.tag.clone(),
                s.files.clone(),
            )
        })
        .collect();

    let epoch = Instant::now();
    // Non-zero means coordinator stopped `AFTER` at `epoch + stop_after_ns`.
    let stop_after_ns = Arc::new(AtomicU64::new(0));
    let stop_driver = stop_after_ns.clone();
    let chain_driver = chain.clone();
    let (ready_tx, ready_rx) = mpsc::channel::<(bool, Vec<usize>)>();
    let cap_cycles =
        ((seconds_per_phase as usize * 6 + 120) * SAMPLE_RATE as usize / FRAMES as usize).max(8192);

    // Dedicated pinned RT audio driver thread. Coordinator and git workers stay
    // on the original unpinned normal-priority mask.
    let driver = std::thread::Builder::new()
        .name("audio-driver".into())
        .spawn(move || -> Result<(Vec<DriverEvent>, usize), String> {
            pin_core(cpu);
            let driver_cpus = allowed_cpus();
            let rt_handle = promote_current_thread_to_real_time(FRAMES, SAMPLE_RATE);
            let driver_realtime = rt_handle.is_ok();
            let limit = getrlimit(Resource::Rttime);
            let _ = setrlimit(
                Resource::Rttime,
                Rlimit {
                    current: limit.maximum,
                    maximum: limit.maximum,
                },
            );
            // Pre-allocate once so the real-time loop never allocates.
            let mut log = Vec::with_capacity(cap_cycles);
            let mut dropped = 0usize;
            let _ = ready_tx.send((driver_realtime, driver_cpus));

            let period =
                Duration::from_nanos(u64::from(FRAMES) * 1_000_000_000 / u64::from(SAMPLE_RATE));
            let deadline_budget = period.mul_f64(DEADLINE);
            let mut cycle = 0u32;
            let mut slot = Instant::now();

            loop {
                let now = Instant::now();
                if slot > now {
                    std::thread::sleep(slot - now);
                }
                let awake = Instant::now();
                let stop_ns = stop_driver.load(Ordering::Acquire);
                if stop_ns > 0 {
                    let stop_ts = epoch + Duration::from_nanos(stop_ns);
                    let trailing = skipped_periods(stop_ts, slot, period);
                    if trailing > 0 {
                        if log.len() < log.capacity() {
                            log.push(DriverEvent::TrailingSkips {
                                start: slot,
                                count: trailing,
                            });
                        } else {
                            dropped += 1;
                        }
                    }
                    break;
                }
                let sched_skips = skipped_periods(awake, slot, period);
                let span_start = slot;
                let slot_k = slot + period * (sched_skips as u32);
                slot = slot_k + period;
                let wake_ns = awake.saturating_duration_since(slot_k).as_nanos() as u64;
                let grid_deadline = slot_k + deadline_budget;

                cycle += 1;
                let mut ev_buf = [Event::default(); 3];
                let ev_len = if cycle % 375 == 1 {
                    for (slot_ev, key) in ev_buf.iter_mut().zip([60u8, 64, 67]) {
                        *slot_ev = Event {
                            kind: EV_NOTE_ON,
                            key,
                            value: 0.7,
                            ..Event::default()
                        };
                    }
                    3
                } else if cycle % 375 == 301 {
                    for (slot_ev, key) in ev_buf.iter_mut().zip([60u8, 64, 67]) {
                        *slot_ev = Event {
                            kind: EV_NOTE_OFF,
                            key,
                            ..Event::default()
                        };
                    }
                    3
                } else {
                    0
                };
                let transport = Transport {
                    flags: TRANSPORT_PLAYING,
                    frames: FRAMES,
                    sample_pos: i64::from(cycle) * i64::from(FRAMES),
                    tempo: 120.0,
                    sig_num: 4,
                    sig_den: 4,
                    ..Transport::default()
                };
                // SAFETY: previous cycle finished cleanly before preparing this one.
                unsafe {
                    write_transport(&chain_driver, transport);
                    write_events(&chain_driver, 0, &ev_buf[..ev_len]);
                }

                let t0 = now_ns();
                start_cycle(&chain_driver, cycle, 0);
                let ok = finish_cycle(
                    &chain_driver,
                    cycle,
                    Duration::ZERO,
                    Some(awake + deadline_budget),
                );
                let t1 = now_ns();
                let finished = Instant::now();

                if ok {
                    let stage = &chain_driver.stages[0];
                    let busy = stage
                        .done_ns
                        .load(Ordering::Relaxed)
                        .saturating_sub(stage.woken_ns.load(Ordering::Relaxed));
                    let overhead_ns = (t1 - t0).saturating_sub(busy);
                    // SAFETY: chain finished above.
                    let out = unsafe { &(&(*chain_driver.buffer_ptr(1)))[0][..FRAMES as usize] };
                    let signal = out.iter().any(|&s| s.abs() > 1e-4);
                    if log.len() < log.capacity() {
                        log.push(DriverEvent::Cycle {
                            span_start,
                            slot_start: slot_k,
                            sched_skips,
                            busy_skips: 0,
                            helper_timeout: false,
                            wake_late: finished > grid_deadline,
                            overhead_ns,
                            wake_ns,
                            signal,
                        });
                    } else {
                        dropped += 1;
                    }
                } else {
                    // Wait until the helper is idle before writing shared memory again,
                    // counting any periodic slots elapsed while blocked.
                    let patience = Instant::now() + Duration::from_secs(2);
                    if !finish_cycle(&chain_driver, cycle, Duration::ZERO, Some(patience)) {
                        return Err(format!("plugin stopped answering in cycle {cycle}"));
                    }
                    let done = Instant::now();
                    let busy_skips = skipped_periods(done, slot, period);
                    slot += period * (busy_skips as u32);
                    if log.len() < log.capacity() {
                        log.push(DriverEvent::Cycle {
                            span_start,
                            slot_start: slot_k,
                            sched_skips,
                            busy_skips,
                            helper_timeout: true,
                            wake_late: false,
                            overhead_ns: 0,
                            wake_ns,
                            signal: false,
                        });
                    } else {
                        dropped += 1;
                    }
                }
            }
            drop(rt_handle);
            Ok((log, dropped))
        })
        .map_err(|e| format!("spawn audio-driver: {e}"))?;

    let (driver_realtime, driver_cpus) = ready_rx
        .recv()
        .map_err(|_| "audio-driver failed to start".to_string())?;

    // Warm up 1 s, then measure baseline with zero Git or disk activity.
    std::thread::sleep(Duration::from_secs(1));
    let before_start = Instant::now();
    std::thread::sleep(Duration::from_secs(seconds_per_phase));
    let before_end = Instant::now();

    let stop_writer = Arc::new(AtomicBool::new(false));
    let commits_done = Arc::new(AtomicUsize::new(0));
    let stop_bg = stop_writer.clone();
    let commits_bg = commits_done.clone();
    let repo_owned = repo_dir.to_path_buf();

    let during_start = Instant::now();
    let writer = std::thread::Builder::new()
        .name("journal-bg".into())
        .spawn(move || -> Result<WorkerOutput, String> {
            let cpus = allowed_cpus();
            let mut intervals = Vec::with_capacity(bg_steps.len());
            let interval = Duration::from_millis(200);
            let mut next = Instant::now();
            let mut idx = 0usize;
            while !stop_bg.load(Ordering::Acquire) && idx < bg_steps.len() {
                let (name, email, msg, ts, tag, files) = &bg_steps[idx];
                let w0 = Instant::now();
                let (oid, _) = commit_step(
                    &repo_owned,
                    &mut prev,
                    files,
                    Some(&parent),
                    CommitMeta {
                        name,
                        email,
                        timestamp: *ts,
                        message: msg,
                        tag: tag.as_deref(),
                    },
                    fsync,
                )?;
                let w1 = Instant::now();
                intervals.push((w0, w1));
                parent = oid;
                commits_bg.fetch_add(1, Ordering::AcqRel);
                idx += 1;
                next += interval;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                }
            }
            Ok(WorkerOutput { cpus, intervals })
        })
        .map_err(|e| format!("spawn journal-bg: {e}"))?;

    std::thread::sleep(Duration::from_secs(seconds_per_phase));
    stop_writer.store(true, Ordering::Release);
    let WorkerOutput {
        cpus: worker_cpus,
        intervals: commit_intervals,
    } = writer
        .join()
        .map_err(|_| "journal thread panicked".to_string())??;
    let during_end = Instant::now();

    // Run `git gc` recording exact monotonic bounds.
    let gc_repo = gc_repo_dir.to_path_buf();
    let gc_thread = std::thread::Builder::new()
        .name("journal-gc".into())
        .spawn(move || -> Result<(Instant, Instant, f64), String> {
            let g0 = Instant::now();
            let dt = run_gc(&gc_repo)?;
            let g1 = Instant::now();
            Ok((g0, g1, dt.as_secs_f64() * 1000.0))
        })
        .map_err(|e| format!("spawn journal-gc: {e}"))?;
    let (gc_start, gc_end, gc_ms) = gc_thread
        .join()
        .map_err(|_| "gc thread panicked".to_string())??;

    let after_start = Instant::now();
    std::thread::sleep(Duration::from_secs(seconds_per_phase));
    let after_end = Instant::now();
    let stop_ns = after_end.saturating_duration_since(epoch).as_nanos().max(1) as u64;
    stop_after_ns.store(stop_ns, Ordering::Release);

    let (log, dropped) = driver
        .join()
        .map_err(|_| "audio-driver panicked".to_string())??;
    if dropped > 0 {
        return Err(format!(
            "audio sample log overflowed ({dropped} cycles dropped)"
        ));
    }

    let period = Duration::from_nanos(u64::from(FRAMES) * 1_000_000_000 / u64::from(SAMPLE_RATE));
    let grid_slots = expand_slots(&log, period);
    let in_window = |s: &GridSlot, a: Instant, b: Instant| s.start >= a && s.start < b;
    let before = summarize_slots(
        grid_slots
            .iter()
            .filter(|s| in_window(s, before_start, before_end)),
    );
    let during = summarize_slots(
        grid_slots
            .iter()
            .filter(|s| in_window(s, during_start, during_end)),
    );
    let during_gc = summarize_slots(grid_slots.iter().filter(|s| in_window(s, gc_start, gc_end)));
    let after = summarize_slots(
        grid_slots
            .iter()
            .filter(|s| in_window(s, after_start, after_end)),
    );
    let commit_overlap = summarize_slots(
        grid_slots
            .iter()
            .filter(|s| overlaps_any(s.start, s.end, &commit_intervals)),
    );
    let gc_bounds = [(gc_start, gc_end)];
    let gc_overlap = summarize_slots(
        grid_slots
            .iter()
            .filter(|s| overlaps_any(s.start, s.end, &gc_bounds)),
    );
    if commit_overlap.scheduled_slots == 0 {
        return Err("no audio slots overlapped any git commit".into());
    }
    if gc_overlap.scheduled_slots == 0 {
        return Err("no audio slots overlapped git gc".into());
    }

    let commit_exposure_ms: f64 = commit_intervals
        .iter()
        .map(|&(a, b)| b.saturating_duration_since(a).as_secs_f64() * 1000.0)
        .sum();
    let gc_exposure_ms = gc_end.saturating_duration_since(gc_start).as_secs_f64() * 1000.0;

    Ok(LiveComparison {
        driver_realtime,
        helper_realtime,
        driver_cpus,
        worker_cpus,
        before,
        during,
        during_gc,
        after,
        commit_overlap,
        gc_overlap,
        commit_exposure_ms,
        gc_exposure_ms,
        commits_landed: commits_done.load(Ordering::Acquire),
        gc_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_periods_counts_overruns_on_absolute_grid() {
        let period = Duration::from_micros(2667);
        let slot = Instant::now();
        assert_eq!(
            skipped_periods(slot + Duration::from_micros(500), slot, period),
            0
        );
        assert_eq!(skipped_periods(slot + period, slot, period), 1);
        assert_eq!(
            skipped_periods(slot + period + Duration::from_micros(100), slot, period),
            1
        );
        assert_eq!(skipped_periods(slot + period * 3, slot, period), 3);
    }

    #[test]
    fn summarize_slots_keeps_counters_disjoint() {
        let t0 = Instant::now();
        let period = Duration::from_micros(3000);
        let events = [
            DriverEvent::Cycle {
                span_start: t0,
                slot_start: t0,
                sched_skips: 0,
                busy_skips: 0,
                helper_timeout: false,
                wake_late: false,
                overhead_ns: 20_000,
                wake_ns: 10_000,
                signal: true,
            },
            DriverEvent::Cycle {
                span_start: t0 + period,
                slot_start: t0 + period * 2,
                sched_skips: 1,
                busy_skips: 2,
                helper_timeout: true,
                wake_late: true,
                overhead_ns: 99_999,
                wake_ns: 80_000,
                signal: false,
            },
            DriverEvent::Cycle {
                span_start: t0 + period * 5,
                slot_start: t0 + period * 5,
                sched_skips: 0,
                busy_skips: 0,
                helper_timeout: false,
                wake_late: true,
                overhead_ns: 30_000,
                wake_ns: 2_300_000,
                signal: false,
            },
        ];
        let slots = expand_slots(&events, period);
        let rep = summarize_slots(slots.iter());
        assert_eq!(rep.scheduled_slots, 6);
        assert_eq!(rep.executed_cycles, 3);
        assert_eq!(rep.sched_skips, 1);
        assert_eq!(rep.busy_skips, 2);
        assert_eq!(rep.helper_timeouts, 1);
        assert_eq!(rep.wake_late_cycles, 1);
        assert_eq!(rep.total_late(), 5);
        assert!(rep.signal);
    }

    #[test]
    fn nominal_slot_bounds_prevent_busy_skip_bleed_and_early_finish_gaps() {
        let t0 = Instant::now();
        let period = Duration::from_micros(2667);
        // Helper times out at slot 0, recovers by 2P + 180us (busy_skips = 1 for slot 1),
        // and slot 2 finishes early at 2P + 500us.
        let events = [
            DriverEvent::Cycle {
                span_start: t0,
                slot_start: t0,
                sched_skips: 0,
                busy_skips: 1,
                helper_timeout: true,
                wake_late: false,
                overhead_ns: 0,
                wake_ns: 10_000,
                signal: false,
            },
            DriverEvent::Cycle {
                span_start: t0 + period * 2,
                slot_start: t0 + period * 2,
                sched_skips: 0,
                busy_skips: 0,
                helper_timeout: false,
                wake_late: false,
                overhead_ns: 20_000,
                wake_ns: 180_000,
                signal: true,
            },
        ];
        let slots = expand_slots(&events, period);

        // Commit at 2P + 50..70us selects only nominal slot 2: 1 slot, 0 late.
        let early_in_2 = [(
            t0 + period * 2 + Duration::from_micros(50),
            t0 + period * 2 + Duration::from_micros(70),
        )];
        let rep_early = summarize_slots(
            slots
                .iter()
                .filter(|s| overlaps_any(s.start, s.end, &early_in_2)),
        );
        assert_eq!(rep_early.scheduled_slots, 1);
        assert_eq!(rep_early.total_late(), 0);

        // Commit at 2P + 900..920us (after cycle 2 finished) still falls inside nominal slot 2.
        let late_in_2 = [(
            t0 + period * 2 + Duration::from_micros(900),
            t0 + period * 2 + Duration::from_micros(920),
        )];
        let rep_late = summarize_slots(
            slots
                .iter()
                .filter(|s| overlaps_any(s.start, s.end, &late_in_2)),
        );
        assert_eq!(rep_late.scheduled_slots, 1);
        assert_eq!(rep_late.total_late(), 0);
    }

    #[test]
    fn phase_boundaries_and_trailing_skips_classify_stalls_at_nominal_starts() {
        let t0 = Instant::now();
        let period = Duration::from_micros(2667);
        let before_start = t0;
        let before_end = t0 + period * 2;
        let during_start = before_end;
        let after_start = before_end + period * 2;
        let after_end = after_start + period * 3;

        // Driver stalls across before_end (slots 0, 1 in BEFORE missed; slot 2 wakes in DURING),
        // then two outstanding AFTER slots (4, 5) remain overdue when STOP fires at after_end.
        let events = [
            DriverEvent::Cycle {
                span_start: t0,
                slot_start: t0 + period * 2,
                sched_skips: 2,
                busy_skips: 0,
                helper_timeout: false,
                wake_late: false,
                overhead_ns: 18_000,
                wake_ns: 20_000,
                signal: true,
            },
            DriverEvent::TrailingSkips {
                start: after_start,
                count: skipped_periods(after_end, after_start, period),
            },
        ];
        let slots = expand_slots(&events, period);
        let in_window = |s: &GridSlot, a: Instant, b: Instant| s.start >= a && s.start < b;

        let before = summarize_slots(
            slots
                .iter()
                .filter(|s| in_window(s, before_start, before_end)),
        );
        assert_eq!(before.scheduled_slots, 2);
        assert_eq!(before.sched_skips, 2);
        assert_eq!(before.total_late(), 2);

        let during = summarize_slots(
            slots
                .iter()
                .filter(|s| in_window(s, during_start, after_start)),
        );
        assert_eq!(during.scheduled_slots, 1);
        assert_eq!(during.executed_cycles, 1);
        assert_eq!(during.total_late(), 0);

        let after = summarize_slots(
            slots
                .iter()
                .filter(|s| in_window(s, after_start, after_end)),
        );
        assert_eq!(after.scheduled_slots, 3);
        assert_eq!(after.sched_skips, 3);
        assert_eq!(after.total_late(), 3);
    }

    #[test]
    fn two_skips_then_recovered_cycle_reports_exact_slot_and_overlap_rates() {
        let t0 = Instant::now();
        let period = Duration::from_micros(2667);
        let events = [DriverEvent::Cycle {
            span_start: t0,
            slot_start: t0 + period * 2,
            sched_skips: 2,
            busy_skips: 0,
            helper_timeout: false,
            wake_late: false,
            overhead_ns: 20_000,
            wake_ns: 15_000,
            signal: true,
        }];
        let slots = expand_slots(&events, period);

        let whole = summarize_slots(slots.iter());
        assert_eq!(whole.scheduled_slots, 3);
        assert_eq!(whole.executed_cycles, 1);
        assert_eq!(whole.sched_skips, 2);
        assert_eq!(whole.total_late(), 2);

        // Commit only during first skip [0, P): 1 late of 1 scheduled slot.
        let first_skip = [(
            t0 + Duration::from_micros(100),
            t0 + Duration::from_micros(2000),
        )];
        let hit_skip = summarize_slots(
            slots
                .iter()
                .filter(|s| overlaps_any(s.start, s.end, &first_skip)),
        );
        assert_eq!(hit_skip.scheduled_slots, 1);
        assert_eq!(hit_skip.sched_skips, 1);
        assert_eq!(hit_skip.total_late(), 1);

        // Commit only during recovered cycle [2P, 2P + 500us): 0 late of 1 scheduled slot.
        let recovered = [(
            t0 + period * 2 + Duration::from_micros(50),
            t0 + period * 2 + Duration::from_micros(400),
        )];
        let hit_recovered = summarize_slots(
            slots
                .iter()
                .filter(|s| overlaps_any(s.start, s.end, &recovered)),
        );
        assert_eq!(hit_recovered.scheduled_slots, 1);
        assert_eq!(hit_recovered.executed_cycles, 1);
        assert_eq!(hit_recovered.sched_skips, 0);
        assert_eq!(hit_recovered.total_late(), 0);
    }
}
