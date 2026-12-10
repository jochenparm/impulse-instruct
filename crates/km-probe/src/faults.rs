//! What the app sees when a helper dies or hangs.

use std::time::{Duration, Instant};

use km_ipc::handover::{finish_cycle, start_cycle};
use rustix::process::{Pid, Signal, kill_process};

use crate::Options;
use crate::handover::{DEADLINE, period, prepare};
use crate::hosted::HostedChain;

const FRAMES: u32 = 128;
/// How long a helper may stay stuck before the app kills it.
const STUCK: Duration = Duration::from_millis(500);

/// Run cycles until `until` returns true or one misses; returns the cycle
/// number reached and whether it missed.
fn drive(chain: &HostedChain, from: u32, count: u32) -> (u32, bool) {
    let period = period(FRAMES);
    for cycle in from..from + count {
        prepare(chain, FRAMES, cycle);
        let started = Instant::now();
        start_cycle(&chain.chain, cycle, 0);
        if !finish_cycle(
            &chain.chain,
            cycle,
            Duration::ZERO,
            Some(started + period.mul_f64(DEADLINE)),
        ) {
            return (cycle, true);
        }
        std::thread::sleep(period.saturating_sub(started.elapsed()));
    }
    (from + count, false)
}

fn signal(chain: &HostedChain, signal: Signal) -> Result<(), String> {
    let pid = Pid::from_raw(chain.helpers[0].pid() as i32).ok_or("helper has no pid")?;
    kill_process(pid, signal).map_err(|e| e.to_string())
}

fn wait_exit(chain: &mut HostedChain, patience: Duration) -> Option<Duration> {
    let started = Instant::now();
    while started.elapsed() < patience {
        if chain.helpers[0].exited() {
            return Some(started.elapsed());
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    None
}

pub fn run(options: &Options) -> Result<(), String> {
    let period_ms = period(FRAMES).as_secs_f64() * 1000.0;

    // A helper that is killed outright.
    let mut chain = HostedChain::start(options, 1, FRAMES, None)?;
    let (cycle, missed) = drive(&chain, 1, 300);
    if missed {
        return Err(format!("healthy helper missed cycle {cycle}"));
    }
    let killed = Instant::now();
    signal(&chain, Signal::KILL)?;
    let (_, missed) = drive(&chain, cycle, 1);
    let noticed = killed.elapsed();
    let exit = wait_exit(&mut chain, Duration::from_secs(1));
    println!(
        "killed helper:  next cycle missed: {}, noticed after {:.2} ms (period {period_ms:.2} ms), exit seen after {}",
        if missed { "yes" } else { "NO" },
        noticed.as_secs_f64() * 1000.0,
        exit.map_or("NEVER".to_string(), |d| format!(
            "{:.2} ms",
            d.as_secs_f64() * 1000.0
        )),
    );

    // A helper that hangs: it stays alive but stops answering.
    let mut chain = HostedChain::start(options, 1, FRAMES, None)?;
    let (cycle, missed) = drive(&chain, 1, 300);
    if missed {
        return Err(format!("healthy helper missed cycle {cycle}"));
    }
    signal(&chain, Signal::STOP)?;
    let stuck = Instant::now();
    let (_, missed) = drive(&chain, cycle, 1);
    // A busy chain is never restarted; the app plays silence and waits.
    std::thread::sleep(STUCK.saturating_sub(stuck.elapsed()));
    let alive = !chain.helpers[0].exited();
    signal(&chain, Signal::KILL)?;
    let exit = wait_exit(&mut chain, Duration::from_secs(1));
    println!(
        "stuck helper:   next cycle missed: {}, still alive after {} ms: {}, killed, exit seen after {}",
        if missed { "yes" } else { "NO" },
        STUCK.as_millis(),
        if alive { "yes" } else { "NO" },
        exit.map_or("NEVER".to_string(), |d| format!(
            "{:.2} ms",
            d.as_secs_f64() * 1000.0
        )),
    );
    Ok(())
}
