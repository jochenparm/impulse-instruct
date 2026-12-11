//! What the browser plays: a phrase rendered off the audio thread, mixed
//! into the master after its chain and fader and before the limiter, so it
//! reaches no strip, bus, stem or bounce, and agents listening to a track
//! or a bus do not hear it.  A new phrase takes the place of the one that
//! plays, and a stop ends it.  The engine allocates and frees nothing:
//! clips come and go boxed, through rings.

use std::sync::{Arc, Mutex, PoisonError};

use rtrb::{Consumer, Producer, RingBuffer};

/// A rendered phrase, at the engine's rate.
pub struct Clip(Vec<[f32; 2]>);

enum Cue {
    Play(Box<Clip>),
    Stop,
}

/// The engine's end: the clip that plays and how far it has played.
pub struct Player {
    cues: Consumer<Cue>,
    /// Clips played out or replaced, to be freed off the audio thread.
    done: Producer<Box<Clip>>,
    playing: Option<(Box<Clip>, usize)>,
}

impl Player {
    /// Take the browser's cues, as far as the ring back has room for the
    /// clip each one replaces.
    pub fn take_cues(&mut self) {
        while self.done.slots() > 0 {
            let Ok(cue) = self.cues.pop() else {
                break;
            };
            let next = match cue {
                Cue::Play(clip) => Some((clip, 0)),
                Cue::Stop => None,
            };
            if let Some((old, _)) = std::mem::replace(&mut self.playing, next) {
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
        let part = &clip.0[*at..(*at + left.len()).min(clip.0.len())];
        for ((l, r), [pl, pr]) in left.iter_mut().zip(right.iter_mut()).zip(part) {
            *l += pl;
            *r += pr;
        }
        *at += part.len();
        // Played out; a full ring keeps it here until the next block.
        if *at == clip.0.len()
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
    cues: Producer<Cue>,
    done: Consumer<Box<Clip>>,
}

impl Previews {
    /// Play `frames`, at the engine's rate, in place of any preview.
    pub fn play(&self, frames: Vec<[f32; 2]>) -> Result<(), String> {
        self.cue(Cue::Play(Box::new(Clip(frames))))
    }

    /// Stop the preview that plays, if one does.
    pub fn stop(&self) -> Result<(), String> {
        self.cue(Cue::Stop)
    }

    fn cue(&self, cue: Cue) -> Result<(), String> {
        let mut sender = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // Free here what the engine is done with.
        while sender.done.pop().is_ok() {}
        let refused = "the engine takes no previews now";
        sender.cues.push(cue).map_err(|_| refused.to_string())
    }
}

/// The rings between the browser and the engine.
pub fn rings() -> (Previews, Player) {
    let (cues_in, cues) = RingBuffer::new(8);
    let (done, done_out) = RingBuffer::new(8);
    let sender = Sender {
        cues: cues_in,
        done: done_out,
    };
    let player = Player {
        cues,
        done,
        playing: None,
    };
    (Previews(Arc::new(Mutex::new(sender))), player)
}
