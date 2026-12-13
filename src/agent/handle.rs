//! How everyone else reaches the agents: the [`Handle`], and the requests it
//! sends the band leader.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(test)]
use crossbeam_channel::unbounded;
use crossbeam_channel::{Receiver, Sender};

use super::{Line, Status, jam};
use crate::audio::capture::Recording;

/// How a prompt turn ended: whether it landed (or ended well with nothing
/// to change), and what it said.
pub type Answer = (bool, Vec<Line>);

/// One request's own stop: set while the request waits, it never runs; set
/// while it runs, nothing of it lands.
#[derive(Clone, Debug, Default)]
pub struct Cancel(pub(super) Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// A request on its way to the Producer: how its turn ends, and its stop.
#[derive(Debug)]
pub struct Asked {
    pub answer: Receiver<Answer>,
    pub cancel: Cancel,
}

/// A prompt waiting for the Producer, with its stop and where to answer.
pub(crate) struct Queued {
    pub(super) prompt: String,
    pub(super) reply: Option<Sender<Answer>>,
    pub(super) cancel: Cancel,
}

pub(crate) enum Input {
    Prompt(Queued),
    Jam(bool, Option<(u64, u64)>),
    Heat(f32),
    Section {
        epoch: u64,
        generation: u64,
        start: u32,
        action: jam::Adjustment,
    },
    Voice(Option<String>),
    /// A clip said while the project of the epoch was open.
    Heard(u64, Recording, Sender<Result<Asked, String>>),
}

/// How everyone else reaches the agents.
#[derive(Clone)]
pub struct Handle {
    pub(super) inputs: Sender<Input>,
    pub(super) status: Arc<Mutex<Status>>,
    /// Only a live session with a configured Producer can submit MIDI charts.
    pub(crate) chart_model: Option<String>,
}

impl Handle {
    /// Ask the Producer for something.  Prompts are served one at a time;
    /// the stop returned is this prompt's alone.
    pub fn prompt(&self, text: &str) -> Cancel {
        self.queue(text, None)
    }

    /// Ask the Producer and hear how that turn ended, whatever else is asked
    /// meanwhile. Nothing arrives if the request is dropped unanswered.
    pub fn ask(&self, text: &str) -> Asked {
        let (reply, answer) = crossbeam_channel::bounded(1);
        let cancel = self.queue(text, Some(reply));
        Asked { answer, cancel }
    }

    fn queue(&self, text: &str, reply: Option<Sender<Answer>>) -> Cancel {
        let cancel = Cancel::default();
        if !text.trim().is_empty() {
            let _ = self.inputs.send(Input::Prompt(Queued {
                prompt: text.trim().to_string(),
                reply,
                cancel: cancel.clone(),
            }));
        }
        cancel
    }

    /// Start or stop the jam.
    pub fn jam(&self, on: bool) {
        let _ = self.inputs.send(Input::Jam(on, None));
    }

    pub(crate) fn jam_when(&self, epoch: u64, generation: u64, on: bool) {
        let _ = self.inputs.send(Input::Jam(on, Some((epoch, generation))));
    }

    pub fn set_heat(&self, heat: f32) {
        let _ = self.inputs.send(Input::Heat(heat.clamp(0.0, 1.0)));
    }

    pub(crate) fn adjust_section_when(
        &self,
        epoch: u64,
        generation: u64,
        start: u32,
        action: jam::Adjustment,
    ) {
        let _ = self.inputs.send(Input::Section {
            epoch,
            generation,
            start,
            action,
        });
    }

    /// Choose the voice the Producer speaks in; `None` switches speech off.
    pub fn set_voice(&self, voice: Option<&str>) {
        let _ = self.inputs.send(Input::Voice(voice.map(str::to_string)));
    }

    /// What the user said while holding the talk key, with the project of
    /// `epoch` open ([`conductor::View::epoch`]): it is transcribed and
    /// becomes a prompt, unless another project is open by then. The
    /// receiver hears how that went: once the prompt is queued, that
    /// request (how its turn ends, and its stop), else why not, as the note
    /// in the Producer's lines. Nothing arrives for a clip too short to be
    /// meant.
    pub fn hear(&self, epoch: u64, clip: Recording) -> Receiver<Result<Asked, String>> {
        let (heard, outcome) = crossbeam_channel::bounded(1);
        let _ = self.inputs.send(Input::Heard(epoch, clip, heard));
        outcome
    }

    pub fn status<R>(&self, read: impl FnOnce(&Status) -> R) -> R {
        read(&self.status.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[cfg(test)]
impl Handle {
    /// A handle without a band leader: the test sets what it shows and reads
    /// what it was sent.
    pub(crate) fn detached() -> (Self, Receiver<Input>) {
        let (inputs, sent) = unbounded();
        let status = Arc::default();
        (
            Self {
                inputs,
                status,
                chart_model: None,
            },
            sent,
        )
    }

    pub(crate) fn show(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
}
