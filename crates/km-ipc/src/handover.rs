//! Running a chain inside one audio cycle.
//!
//! The app stamps a cycle number into the first stage's `go` word and wakes
//! it.  Each stage processes, stamps its `done` word, then stamps and wakes
//! the next stage's `go` — or, for the last stage, the chain's `done` word
//! the app is sleeping on.  K stages therefore cost K+1 wake-ups instead of
//! 2K round trips through the app.
//!
//! Waiting is "sleep until this word is no longer the value I saw", so a
//! wake that arrives before the sleep is harmless, and a stage that already
//! finished costs no system call.
//!
//! Ownership of the plain data in [`ChainShm`] follows the cycle:
//! - chain idle (the app saw `done == cycle`): the app owns transport, every
//!   stage's events and both buffers;
//! - stage running (woke for `cycle`, has not stamped `done`): that stage
//!   owns its events and key (read), transport (read), its input buffer (read) and
//!   its output buffer (write). A MIDI effect also owns the event buffer of
//!   its successor until it hands off the cycle.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::thread::futex::{self, Flags, Timespec};
use rustix::time::{ClockId, clock_gettime};

use crate::shm::{ChainShm, Event, MAX_EVENTS, MAX_FRAMES, MAX_STAGE_EVENTS, TAIL, Transport};

/// Monotonic nanoseconds, comparable across the app and its helpers.
pub fn now_ns() -> u64 {
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// Sleep until `word` differs from `seen`; returns the new value, or `None`
/// once `deadline` has passed.  Spins for `spin` first (zero = never).
fn wait_change(
    word: &AtomicU32,
    seen: u32,
    spin: Duration,
    deadline: Option<Instant>,
) -> Option<u32> {
    let spin_until = (!spin.is_zero()).then(|| Instant::now() + spin);
    loop {
        let now = word.load(Ordering::Acquire);
        if now != seen {
            return Some(now);
        }
        if spin_until.is_some_and(|until| Instant::now() < until) {
            std::hint::spin_loop();
            continue;
        }
        let timeout = match deadline {
            None => None,
            Some(deadline) => {
                let left = deadline.checked_duration_since(Instant::now())?;
                Some(Timespec {
                    tv_sec: left.as_secs() as i64,
                    tv_nsec: left.subsec_nanos() as _,
                })
            }
        };
        // Shared (not PRIVATE) flags: the waker is another process.
        match futex::wait(word, Flags::empty(), seen, timeout.as_ref()) {
            // Woken, value already changed, or interrupted: re-check.
            Ok(()) | Err(Errno::AGAIN) | Err(Errno::INTR) => {}
            Err(_) => {
                let now = word.load(Ordering::Acquire);
                return (now != seen).then_some(now);
            }
        }
    }
}

fn stamp_and_wake(word: &AtomicU32, cycle: u32) {
    word.store(cycle, Ordering::Release);
    let _ = futex::wake(word, Flags::empty(), 1);
}

// ── app side ────────────────────────────────────────────────────────────────

/// Start `cycle` at stage `first`.  The chain must be idle, i.e. the previous
/// cycle was seen finished; a chain that missed its deadline is still busy
/// and must not be restarted until [`chain_idle`] says so.
pub fn start_cycle(chain: &ChainShm, cycle: u32, first: usize) {
    stamp_and_wake(&chain.stages[first].go, cycle);
}

/// Continue a completed instrument segment through its audio inserts.
/// The callback has aligned the signal and still owns the idle chain.
/// Clear the first completion before waking the next stage, so waiting
/// for the same cycle cannot accept the instrument's earlier result.
pub fn resume_cycle(chain: &ChainShm, cycle: u32, first: usize) -> bool {
    if cycle == 0
        || chain.stages[first].go.load(Ordering::Acquire) == cycle
        || chain
            .done
            .compare_exchange(cycle, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return false;
    }
    start_cycle(chain, cycle, first);
    true
}

/// Wait for the chain to finish `cycle`.  `false` means the deadline passed
/// first: play silence for this chain and do not start another cycle on it
/// yet.
pub fn finish_cycle(
    chain: &ChainShm,
    cycle: u32,
    spin: Duration,
    deadline: Option<Instant>,
) -> bool {
    loop {
        let done = chain.done.load(Ordering::Acquire);
        if done == cycle {
            return true;
        }
        if wait_change(&chain.done, done, spin, deadline).is_none() {
            return chain.done.load(Ordering::Acquire) == cycle;
        }
    }
}

/// Whether the chain has finished `cycle` (non-blocking).
pub fn chain_idle(chain: &ChainShm, cycle: u32) -> bool {
    chain.done.load(Ordering::Acquire) == cycle
}

/// Fill one stage's input events for the coming cycle.  Excess events are
/// dropped, never written out of bounds; returns how many were taken.
///
/// # Safety
/// The chain must be idle.
pub unsafe fn write_events(chain: &ChainShm, stage: usize, events: &[Event]) -> usize {
    let n = events.len().min(MAX_EVENTS);
    let s = &chain.stages[stage];
    // SAFETY: idle chain, so the app owns the event buffer; `n` is in bounds.
    unsafe { (&mut (*s.events_ptr()))[..n].copy_from_slice(&events[..n]) };
    s.n_in.store(n as u32, Ordering::Release);
    n
}

/// Merge a MIDI effect's time-ordered output with the next stage's controls.
/// On a tie the destination sees its own controls before the incoming notes.
///
/// # Safety
/// Only the running stage may call this, once before `stage_done`. Its
/// successor must be waiting for this handover and the input slice must
/// be independent of that successor's event buffer.
pub unsafe fn forward_midi(chain: &ChainShm, stage: usize, events: &[Event]) -> usize {
    let source = &chain.stages[stage];
    let next = source.next.load(Ordering::Relaxed) as usize;
    if source.midi_effect.load(Ordering::Relaxed) == 0 || next == stage || events.is_empty() {
        return 0;
    }
    let Some(target) = chain.stages.get(next) else {
        return 0;
    };
    let mut controls = (target.n_in.load(Ordering::Acquire) as usize).min(MAX_EVENTS);
    let n = events.len().min(MAX_EVENTS);
    let total = controls + n;
    // SAFETY: the next stage has not been woken yet. Both producers are
    // bounded by MAX_EVENTS, so their combined input fits without truncation.
    let dest = unsafe { &mut *target.events_ptr() };
    // Merge backwards to avoid overwriting controls still to be read.
    for (i, &event) in events[..n].iter().enumerate().rev() {
        while controls > 0 && dest[controls - 1].offset > event.offset {
            dest[controls + i] = dest[controls - 1];
            controls -= 1;
        }
        dest[controls + i] = event;
    }
    target.n_in.store(total as u32, Ordering::Release);
    n
}

/// Set the transport for the coming cycle (`frames` is clamped).
///
/// # Safety
/// The chain must be idle.
pub unsafe fn write_transport(chain: &ChainShm, mut transport: Transport) {
    transport.frames = transport.frames.min(MAX_FRAMES as u32);
    // SAFETY: idle chain, so the app owns the transport.
    unsafe { *chain.transport_ptr() = transport };
}

// ── helper side ─────────────────────────────────────────────────────────────

/// Sleep until this stage is told to run a cycle other than `last`.
/// `None` on timeout, so the caller can check whether it should quit.
pub fn wait_go(
    chain: &ChainShm,
    stage: usize,
    last: u32,
    spin: Duration,
    deadline: Option<Instant>,
) -> Option<u32> {
    let cycle = wait_change(&chain.stages[stage].go, last, spin, deadline)?;
    chain.stages[stage]
        .woken_ns
        .store(now_ns(), Ordering::Relaxed);
    Some(cycle)
}

/// What a running stage works on.
pub struct Block<'a> {
    pub transport: &'a Transport,
    pub events: &'a [Event],
    pub input: [&'a [f32]; 2],
    pub key: [&'a [f32]; 2],
    pub output: [&'a mut [f32]; 2],
}

/// The running stage's view of the block.
///
/// # Safety
/// The caller is the audio thread of `stage`, between [`wait_go`] returning
/// a cycle and [`stage_done`] for it.
pub unsafe fn block<'a>(chain: &'a ChainShm, stage: usize) -> Block<'a> {
    let s = &chain.stages[stage];
    // SAFETY: a running stage owns these for reading (see module docs).
    let transport = unsafe { &*chain.transport_ptr() };
    let frames = (transport.frames as usize).min(MAX_FRAMES);
    let n = (s.n_in.load(Ordering::Acquire) as usize).min(MAX_STAGE_EVENTS);
    let events = unsafe { &(&(*s.events_ptr()))[..n] };
    let key = unsafe { &*s.key_ptr() };
    let io = s.io.load(Ordering::Relaxed) as usize & 1;
    // SAFETY: input and output are different buffers (`io` and `io ^ 1`),
    // and the running stage is the only party touching either.
    let (input, output) = unsafe { (&*chain.buffer_ptr(io), &mut *chain.buffer_ptr(io ^ 1)) };
    let [out_l, out_r] = output;
    Block {
        transport,
        events,
        input: [&input[0][..frames], &input[1][..frames]],
        key: [&key[0][..frames], &key[1][..frames]],
        output: [&mut out_l[..frames], &mut out_r[..frames]],
    }
}

/// Mark `cycle` finished for `stage` and pass the chain on.
pub fn stage_done(chain: &ChainShm, stage: usize, cycle: u32) {
    let s = &chain.stages[stage];
    s.done_ns.store(now_ns(), Ordering::Relaxed);
    s.done.store(cycle, Ordering::Release);
    match s.next.load(Ordering::Relaxed) {
        TAIL => stamp_and_wake(&chain.done, cycle),
        next => match chain.stages.get(next as usize) {
            Some(next) => stamp_and_wake(&next.go, cycle),
            // A corrupt link must not index out of bounds; end the chain.
            None => stamp_and_wake(&chain.done, cycle),
        },
    }
}
