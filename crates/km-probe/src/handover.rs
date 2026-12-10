//! How much one audio cycle costs beyond the plugins' own processing.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use audio_thread_priority::promote_current_thread_to_real_time;
use km_ipc::handover::{finish_cycle, now_ns, start_cycle, write_events, write_transport};
use km_ipc::shm::{EV_NOTE_ON, Event, TRANSPORT_PLAYING, Transport};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::{CpuSet, sched_setaffinity};

use crate::Options;
use crate::hosted::{HostedChain, SAMPLE_RATE};

/// The share of the period the app waits before it gives up on a chain.
pub const DEADLINE: f64 = 0.85;

/// CPU for chain `index`: the first thread of a performance core, leaving
/// core 0 to the driver.  (On this machine CPUs 0-15 are performance cores.)
pub fn chain_cpu(index: usize) -> u16 {
    (2 + 2 * (index % 7)) as u16
}

pub fn pin_current_thread(cpu: u16) {
    let mut set = CpuSet::new();
    set.set(usize::from(cpu));
    let _ = sched_setaffinity(None, &set);
}

pub fn period(frames: u32) -> Duration {
    Duration::from_nanos(u64::from(frames) * 1_000_000_000 / u64::from(SAMPLE_RATE))
}

/// Prepare every stage of `chain` for a cycle of `frames`.
pub fn prepare(chain: &HostedChain, frames: u32, cycle: u32) {
    let note = Event {
        kind: EV_NOTE_ON,
        key: 69,
        value: 0.8,
        ..Event::default()
    };
    let transport = Transport {
        flags: TRANSPORT_PLAYING,
        frames,
        sample_pos: i64::from(cycle) * i64::from(frames),
        tempo: 120.0,
        sig_num: 4,
        sig_den: 4,
        ..Transport::default()
    };
    // SAFETY: the caller only prepares a chain it has seen finish its last
    // cycle, so the chain is idle.
    unsafe {
        write_transport(&chain.chain, transport);
        for stage in 0..chain.helpers.len() {
            let events: &[Event] = if cycle == 1 && stage == 0 {
                &[note]
            } else {
                &[]
            };
            write_events(&chain.chain, stage, events);
        }
    }
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn micros(ns: u64) -> f64 {
    ns as f64 / 1000.0
}

/// Ask the kernel to keep every core out of its sleep states for as long as
/// the returned file stays open.  Root-only unless the device was opened up.
fn keep_awake() -> Option<std::fs::File> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/cpu_dma_latency")
        .ok()?;
    file.write_all(&0i32.to_ne_bytes()).ok()?;
    Some(file)
}

pub fn run(options: &Options) -> Result<(), String> {
    let _awake = options.keep_awake.then(keep_awake).flatten();
    if options.keep_awake {
        let state = if _awake.is_some() {
            "held at 0"
        } else {
            "NOT PERMITTED (root only)"
        };
        println!("cpu wake-up latency limit: {state}");
    }
    println!(
        "frames  period_us  chains  stages  pinned  rt_helpers  cycles  wake_p50  \
         over_p50  over_p99  over_p99.9  over_max  worst_%period  misses  signal"
    );
    for &frames in &options.frames {
        measure(options, frames)?;
    }
    Ok(())
}

fn measure(options: &Options, frames: u32) -> Result<(), String> {
    let chains: Vec<HostedChain> = (0..options.chains)
        .map(|i| {
            // With --same-core the first chain shares the driver's core: the
            // driver sleeps while the chain runs, so nothing has to be woken.
            let cpu = match (options.pin, options.same_core, i) {
                (false, _, _) => None,
                (true, true, 0) => Some(0),
                (true, true, i) => Some(chain_cpu(i - 1)),
                (true, false, i) => Some(chain_cpu(i)),
            };
            HostedChain::start(options, options.stages, frames, cpu)
        })
        .collect::<Result<_, _>>()?;
    let helpers = options.chains * options.stages;
    let realtime: usize = chains.iter().map(|c| c.realtime).sum();

    // The driver stands in for the app's audio callback, which has
    // real-time priority from the audio server.
    let _priority = promote_current_thread_to_real_time(frames, SAMPLE_RATE);
    // The priority crate allows one buffer period of real-time CPU time
    // without a blocking call; sorting the samples at the end takes longer.
    let limit = getrlimit(Resource::Rttime);
    let _ = setrlimit(
        Resource::Rttime,
        Rlimit {
            current: limit.maximum,
            maximum: limit.maximum,
        },
    );
    if options.pin {
        pin_current_thread(0);
    }
    let period = period(frames);
    let cycles = (u64::from(options.seconds) * u64::from(SAMPLE_RATE) / u64::from(frames)) as usize;
    let mut overhead = Vec::with_capacity(cycles);
    let mut wake = Vec::with_capacity(cycles);
    let mut misses = 0usize;
    let mut next = Instant::now() + period;
    for cycle in 1..=cycles as u32 {
        for chain in &chains {
            prepare(chain, frames, cycle);
        }
        let started = Instant::now();
        let t0 = now_ns();
        for chain in &chains {
            start_cycle(&chain.chain, cycle, 0);
        }
        let deadline = started + period.mul_f64(DEADLINE);
        let mut all_done = true;
        for chain in &chains {
            all_done &= finish_cycle(&chain.chain, cycle, Duration::ZERO, Some(deadline));
        }
        let t1 = now_ns();
        if all_done {
            let busiest = chains
                .iter()
                .map(|c| {
                    (0..c.helpers.len())
                        .map(|s| {
                            let stage = &c.chain.stages[s];
                            stage
                                .done_ns
                                .load(Ordering::Relaxed)
                                .saturating_sub(stage.woken_ns.load(Ordering::Relaxed))
                        })
                        .sum::<u64>()
                })
                .max()
                .unwrap_or(0);
            overhead.push((t1 - t0).saturating_sub(busiest));
            let first = &chains[0].chain.stages[0];
            wake.push(first.woken_ns.load(Ordering::Relaxed).saturating_sub(t0));
        } else {
            misses += 1;
            // A late chain is still busy: wait for it before the next cycle.
            let patience = Instant::now() + Duration::from_secs(2);
            for chain in &chains {
                if !finish_cycle(&chain.chain, cycle, Duration::ZERO, Some(patience)) {
                    return Err(format!("a helper stopped answering in cycle {cycle}"));
                }
            }
        }
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
            next += period;
        } else {
            next = now + period;
        }
    }

    // SAFETY: the last cycle has finished, so the chain is idle.
    let signal =
        unsafe { &(&(*chains[0].chain.buffer_ptr(chains[0].output())))[0][..frames as usize] }
            .iter()
            .any(|&s| s != 0.0);
    overhead.sort_unstable();
    wake.sort_unstable();
    let max = overhead.last().copied().unwrap_or(0);
    println!(
        "{frames:>6}  {:>9.0}  {:>6}  {:>6}  {:>6}  {:>10}  {:>6}  {:>8.1}  {:>8.1}  {:>8.1}  {:>10.1}  {:>8.1}  {:>13.1}  {:>6}  {}",
        micros(period.as_nanos() as u64),
        options.chains,
        options.stages,
        if options.pin { "yes" } else { "no" },
        format!("{realtime}/{helpers}"),
        cycles,
        micros(percentile(&wake, 0.5)),
        micros(percentile(&overhead, 0.5)),
        micros(percentile(&overhead, 0.99)),
        micros(percentile(&overhead, 0.999)),
        micros(max),
        100.0 * max as f64 / period.as_nanos() as f64,
        misses,
        if signal { "yes" } else { "NO" },
    );
    Ok(())
}

/// How many helpers get real-time priority before the system refuses.
pub fn grants(options: &Options) -> Result<(), String> {
    let started = Instant::now();
    let mut alive = Vec::new();
    let mut granted = 0;
    let mut first_refusal = None;
    for n in 1..=options.max {
        let chain = HostedChain::start(options, 1, 128, None)?;
        if chain.realtime == 1 {
            granted += 1;
        } else if first_refusal.is_none() {
            first_refusal = Some(n);
        }
        alive.push(chain);
    }
    println!(
        "helpers started: {}, with real-time priority: {granted}, first refusal: {}, took {:.1} s",
        options.max,
        first_refusal.map_or("none".to_string(), |n| format!("helper #{n}")),
        started.elapsed().as_secs_f64(),
    );
    println!(
        "(RTKit also limits requests per 20 s; a refusal late in a fast run can be that limit)"
    );
    Ok(())
}
