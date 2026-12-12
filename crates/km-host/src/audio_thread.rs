//! The helper's audio thread: serve one stage of a chain.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use km_ipc::handover::{block, forward_midi, stage_done, wait_go};
use km_ipc::shm::Chain;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::{CpuSet, sched_setaffinity};

use crate::backend::Processor;
use crate::midi_input::MidiInput;
use crate::midi_output::MidiOutput;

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
        // Taken here, before the app hears that activation succeeded: any
        // cycle it starts afterwards differs from this value.  (Read on the
        // audio thread instead, the first cycle could be mistaken for an
        // old one and lost.)
        let mut last = chain.stages[stage].go.load(Ordering::Acquire);
        let handle = std::thread::Builder::new()
            .name("km-audio".into())
            .spawn(move || {
                let mut input = MidiInput::new();
                let mut midi = MidiOutput::new();
                if let Some(cpu) = cpu {
                    let mut set = CpuSet::new();
                    set.set(usize::from(cpu));
                    // Best effort: an unpinned thread still works.
                    let _ = sched_setaffinity(None, &set);
                }
                // Real-time priority: directly if the limits allow it, else
                // through RTKit.  Kept until the thread ends.  `KM_HOST_NO_RT`
                // exists so a measurement can show what a refusal costs.
                let priority = std::env::var_os("KM_HOST_NO_RT").is_none().then(|| {
                    audio_thread_priority::promote_current_thread_to_real_time(
                        max_frames,
                        sample_rate,
                    )
                });
                // The priority crate limits real-time CPU time without a
                // blocking call to one buffer period (soft limit), and going
                // over it raises SIGXCPU, which kills the process: one slow
                // block (a synth building its tables) would take the helper
                // down.  Raise the soft limit to the hard one RTKit insists
                // on (200 ms by default), which stays as the guard against a
                // plugin that spins forever.
                let limit = getrlimit(Resource::Rttime);
                if limit.current != limit.maximum {
                    let _ = setrlimit(
                        Resource::Rttime,
                        Rlimit {
                            current: limit.maximum,
                            maximum: limit.maximum,
                        },
                    );
                }
                let _ = promoted_tx.send(matches!(priority, Some(Ok(_))));
                while !stop.load(Ordering::Relaxed) {
                    processor.service_control();
                    let deadline = Instant::now() + QUIT_POLL;
                    let Some(cycle) = wait_go(&chain, stage, last, Duration::ZERO, Some(deadline))
                    else {
                        continue;
                    };
                    // SAFETY: this thread is the stage, between `wait_go`
                    // returning a cycle and `stage_done` for it.
                    let mut b = unsafe { block(&chain, stage) };
                    let words = &chain.stages[stage];
                    let effect = words.midi_effect.load(Ordering::Relaxed) != 0;
                    b.events =
                        input.prepare(b.events, words.reset_notes.load(Ordering::Relaxed) != 0);
                    midi.begin(if effect { b.output[0].len() as u32 } else { 0 });
                    processor.process(&mut b, &mut midi);
                    if effect {
                        // SAFETY: this stage still owns its successor's event input.
                        unsafe { forward_midi(&chain, stage, midi.events()) };
                    }
                    stage_done(&chain, stage, cycle);
                    last = cycle;
                }
                processor.stop();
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
