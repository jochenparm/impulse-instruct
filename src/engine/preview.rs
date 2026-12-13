//! What the browser plays: a phrase rendered off the audio thread, mixed
//! into the master after its chain and fader and before the limiter, so it
//! reaches no strip, bus, stem or bounce, and agents listening to a track
//! or a bus do not hear it.  A new phrase takes the place of the one that
//! plays, and a stop ends it.  The engine allocates and frees nothing:
//! clips come and go boxed, through rings.

use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use rtrb::{Consumer, Producer, RingBuffer};

/// A rendered phrase, at the engine's rate.
pub struct Clip {
    frames: Arc<[[f32; 2]]>,
    generation: u64,
}

/// The engine's end: the clip that plays and how far it has played.
pub struct Player {
    cues: Consumer<Box<Clip>>,
    generation: Arc<AtomicU64>,
    /// Clips played out or replaced, to be freed off the audio thread.
    done: Producer<Box<Clip>>,
    playing: Option<(Box<Clip>, usize)>,
}

impl Player {
    /// Take the browser's cues, as far as the ring back has room for the
    /// clip each one replaces.
    pub fn take_cues(&mut self) {
        while self.done.slots() > 0 {
            let Ok(clip) = self.cues.pop() else {
                break;
            };
            if let Some((old, _)) = self.playing.replace((clip, 0)) {
                let _ = self.done.push(old);
            }
        }
    }

    /// Add the clip's next frames to `left` and `right`, as many as they
    /// hold.
    pub fn mix(&mut self, left: &mut [f32], right: &mut [f32]) {
        let Some((clip, at)) = &mut self.playing else {
            return;
        };
        // Stop can invalidate even a full queue. Retire a cancelled clip on
        // the usual return ring, without sounding it while that ring is full.
        if clip.generation != self.generation.load(Ordering::Acquire) {
            *at = clip.frames.len();
        }
        let part = &clip.frames[*at..(*at + left.len()).min(clip.frames.len())];
        for ((l, r), [pl, pr]) in left.iter_mut().zip(right.iter_mut()).zip(part) {
            *l += pl;
            *r += pr;
        }
        *at += part.len();
        // Played out; a full ring keeps it here until the next block.
        if *at == clip.frames.len()
            && self.done.slots() > 0
            && let Some((played, _)) = self.playing.take()
        {
            let _ = self.done.push(played);
        }
    }
}

/// The browser's end: play a phrase on the output, or stop it.
#[derive(Clone)]
pub struct Previews(Arc<Mutex<Sender>>);

struct Sender {
    cues: Producer<Box<Clip>>,
    generation: Arc<AtomicU64>,
    done: Consumer<Box<Clip>>,
}

impl Previews {
    /// Play `frames`, at the engine's rate, in place of any preview.
    pub fn play(&self, frames: Vec<[f32; 2]>) -> Result<(), String> {
        self.play_shared(frames.into())
    }

    pub(crate) fn play_shared(&self, frames: Arc<[[f32; 2]]>) -> Result<(), String> {
        let mut sender = self.reclaim_played();
        let generation = sender.generation.load(Ordering::Relaxed);
        sender
            .cues
            .push(Box::new(Clip { frames, generation }))
            .map_err(|_| "the engine takes no previews now".to_owned())
    }

    /// Invalidate every queued or playing clip, even while the callback is stalled.
    pub fn stop(&self) -> Result<(), String> {
        self.reclaim_played()
            .generation
            .fetch_add(1, Ordering::Release);
        Ok(())
    }

    fn reclaim_played(&self) -> MutexGuard<'_, Sender> {
        let mut sender = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while sender.done.pop().is_ok() {}
        sender
    }
}

/// The rings between the browser and the engine.
pub fn rings() -> (Previews, Player) {
    let (cues_in, cues) = RingBuffer::new(8);
    let (done, done_out) = RingBuffer::new(8);
    let generation = Arc::new(AtomicU64::new(0));
    let sender = Sender {
        generation: generation.clone(),
        cues: cues_in,
        done: done_out,
    };
    let player = Player {
        generation,
        cues,
        done,
        playing: None,
    };
    (Previews(Arc::new(Mutex::new(sender))), player)
}
