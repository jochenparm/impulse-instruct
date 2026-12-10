//! The helper's audio thread: serve one stage of a chain.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use km_ipc::handover::{block, stage_done, wait_go};
use km_ipc::shm::Chain;
use rustix::thread::{CpuSet, sched_setaffinity};

use crate::backend::Processor;

/// How long the thread sleeps between checks of the quit flag while no
/// cycle arrives.
const QUIT_POLL: Duration = Duration::from_millis(100);

pub struct AudioThread {
    quit: Arc<AtomicBool>,
    handle: JoinHandle<Box<dyn Processor>>,
    /// Whether the thread got real-time priority.
    pub realtime: bool,
}

impl AudioThread {
    /// Start serving `stage` of `chain` with `processor`.
    pub fn spawn(
        chain: Chain,
        stage: usize,
        mut processor: Box<dyn Processor>,
        sample_rate: u32,
        max_frames: u32,
        cpu: Option<u16>,
    ) -> std::io::Result<AudioThread> {
        let quit = Arc::new(AtomicBool::new(false));
        let stop = quit.clone();
        let (promoted_tx, promoted_rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("km-audio".into())
            .spawn(move || {
                if let Some(cpu) = cpu {
                    let mut set = CpuSet::new();
                    set.set(usize::from(cpu));
                    // Best effort: an unpinned thread still works.
                    let _ = sched_setaffinity(None, &set);
                }
                // Real-time priority: directly if the limits allow it, else
                // through RTKit.  Kept until the thread ends.
                let priority = audio_thread_priority::promote_current_thread_to_real_time(
                    max_frames,
                    sample_rate,
                );
                let _ = promoted_tx.send(priority.is_ok());
                // Start from whatever cycle is current, so a helper joining a
                // running chain does not replay an old one.
                let mut last = chain.stages[stage].go.load(Ordering::Acquire);
                while !stop.load(Ordering::Relaxed) {
                    let deadline = Instant::now() + QUIT_POLL;
                    let Some(cycle) = wait_go(&chain, stage, last, Duration::ZERO, Some(deadline))
                    else {
                        continue;
                    };
                    // SAFETY: this thread is the stage, between `wait_go`
                    // returning a cycle and `stage_done` for it.
                    let mut b = unsafe { block(&chain, stage) };
                    processor.process(&mut b);
                    stage_done(&chain, stage, cycle);
                    last = cycle;
                }
                processor
            })?;
        let realtime = promoted_rx.recv().unwrap_or(false);
        Ok(AudioThread {
            quit,
            handle,
            realtime,
        })
    }

    /// Stop the thread and get the processor back for deactivation on the
    /// main thread.  `None` if the plugin panicked while processing.
    pub fn stop(self) -> Option<Box<dyn Processor>> {
        self.quit.store(true, Ordering::Relaxed);
        self.handle.join().ok()
    }
}
