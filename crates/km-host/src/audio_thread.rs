//! The helper's audio thread: serve one stage of a chain.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use km_ipc::handover::{Block, block, forward_midi, stage_done, wait_go};
use km_ipc::shm::{Chain, EV_PARAM, Event, Transport};
use rtrb::{Consumer, Producer, RingBuffer};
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
    controls: Producer<(Vec<Event>, Instant)>,
    finished: Consumer<(Vec<Event>, bool)>,
    awaiting_controls: bool,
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
        let (controls, mut requests) = RingBuffer::<(Vec<Event>, Instant)>::new(1);
        let (mut replies, finished) = RingBuffer::new(1);
        let main = std::thread::current();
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
                    if let Ok((events, deadline)) = requests.pop() {
                        let transport = Transport {
                            frames: 1,
                            ..Transport::default()
                        };
                        let (mut left, mut right) = ([0.0], [0.0]);
                        let mut private = Block {
                            transport: &transport,
                            events: &events,
                            input: [&[0.0], &[0.0]],
                            key: [&[0.0], &[0.0]],
                            output: [&mut left, &mut right],
                        };
                        midi.begin(0);
                        let ok =
                            Instant::now() < deadline && processor.process(&mut private, &mut midi);
                        // Only one request may be outstanding. Return its allocation to main.
                        replies
                            .push((events, ok))
                            .expect("uncollected control block");
                        main.unpark();
                    }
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
            controls,
            finished,
            awaiting_controls: false,
            realtime,
        })
    }

    /// Run controls on the processor's thread, even if its shared chain never wakes.
    pub fn apply_parameters(&mut self, values: &[(u32, f64)]) -> Result<(), String> {
        if self.awaiting_controls && self.finished.pop().is_err() {
            return Err("the previous editor control block is still running".into());
        }
        let events = values
            .iter()
            .map(|&(id, value)| Event {
                kind: EV_PARAM,
                id,
                value,
                ..Event::default()
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(2);
        self.controls
            .push((events, deadline))
            .expect("no pending control block");
        self.awaiting_controls = true;
        loop {
            if let Ok((_, ok)) = self.finished.pop() {
                self.awaiting_controls = false;
                return if ok {
                    Ok(())
                } else {
                    Err("the plugin could not process its editor controls".into())
                };
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err("timed out applying editor controls".into());
            };
            std::thread::park_timeout(left);
        }
    }

    /// Stop the thread and get the processor back for deactivation on the
    /// main thread.  `None` if the plugin panicked while processing.
    pub fn stop(self) -> Option<Box<dyn Processor>> {
        self.quit.store(true, Ordering::Relaxed);
        self.handle.join().ok()
    }
}
