//! What agents reach outside the project: the engine (to hear the mix and
//! to read or replace an instrument's sound) and the folder their knowledge
//! is kept in.  Tests put their own in.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::supervisor::{ListenPoint, Listened, Preset, Supervisor};
use crate::model::{TrackId, mixer::InsertInstance};

use super::voice::{self, Hears, Speech, Synth};

/// How agents hear the mix: the last `seconds` that sounded at a point.
pub type Ears = Arc<dyn Fn(ListenPoint, f32) -> Result<Listened, String> + Send + Sync>;

/// What the engine answers about the instrument on a track.
pub type Asks<T> = Arc<dyn Fn(TrackId, &str) -> Result<T, String> + Send + Sync>;
/// Read the state of an instrument, optionally bound to its project and allocation.
pub type ReadState = Arc<
    dyn Fn(TrackId, &str, Option<(u64, &InsertInstance)>) -> Result<Vec<u8>, String> + Send + Sync,
>;
/// What the engine is given for the instrument on a track, for the project
/// of an epoch if one is named.
pub type PluginWrite<T> =
    Arc<dyn Fn(TrackId, &str, T, Option<u64>) -> Result<(), String> + Send + Sync>;

/// Send audio to a track's mixer input, for the project of an epoch if one
/// is named.
pub type Gives<T> = Arc<dyn Fn(TrackId, T, Option<u64>) -> Result<(), String> + Send + Sync>;

const NO_ENGINE: &str = "the app runs without an audio device";

#[derive(Clone)]
pub struct Outside {
    pub ears: Ears,
    /// An instrument's complete sound, as its plugin saves it.
    pub state: ReadState,
    /// Put such a sound into the instrument on a track.
    pub set_state: PluginWrite<Vec<u8>>,
    /// The presets the instrument on a track ships with.
    pub presets: Asks<Vec<Preset>>,
    /// Load one of them, by its id.
    pub load_preset: PluginWrite<String>,
    /// The speech model: a line of text in a voice becomes sound.
    pub synth: Synth,
    /// Play sound on a track that has no instrument.
    pub speak: Gives<Speech>,
    /// The transcription model: a recorded clip becomes words.
    pub hear: Hears,
    /// `~/.kapellmeister`: plugin profiles and the sound library are in it.
    pub home: PathBuf,
    /// Saving and opening projects by name; `None` where there are none.
    pub projects: Option<crate::projects::Handle>,
}

impl Outside {
    /// The engine behind `supervisor`, or none when the app runs without an
    /// audio device.
    pub fn new(supervisor: Option<Supervisor>, home: PathBuf) -> Outside {
        let (reads, writes) = (supervisor.clone(), supervisor.clone());
        let (lists, loads) = (supervisor.clone(), supervisor.clone());
        let speaks = supervisor.clone();
        Outside {
            ears: ears(supervisor),
            state: Arc::new(move |track, plugin, owner| match &reads {
                Some(supervisor) => supervisor.instrument_state(track, plugin, owner),
                None => Err(format!("{NO_ENGINE}, so no plugin runs")),
            }),
            set_state: Arc::new(move |track, plugin, state, epoch| match &writes {
                Some(supervisor) => supervisor.set_state_for(track, plugin, state, epoch),
                None => Err(format!("{NO_ENGINE}, so no plugin runs")),
            }),
            presets: Arc::new(move |track, plugin| match &lists {
                Some(supervisor) => supervisor.presets_for(track, plugin),
                None => Ok(Vec::new()),
            }),
            load_preset: Arc::new(move |track, plugin, id, epoch| match &loads {
                Some(supervisor) => supervisor.load_preset_for(track, plugin, &id, epoch),
                None => Err(format!("{NO_ENGINE}, so no plugin runs")),
            }),
            synth: Arc::new(voice::synthesize),
            speak: voice::player(speaks),
            hear: Arc::new(voice::transcribe),
            home,
            projects: None,
        }
    }

    /// The same, for a session that may not call a model provider:
    /// nothing is said and nothing is transcribed.
    pub fn without_provider(mut self) -> Outside {
        (self.synth, self.hear) = voice::no_provider();
        self
    }

    /// The same, for a stand-in script (`--mock-script`): every line is
    /// said as a short tone, and each clip with sound in it said the next
    /// of `heard`.
    pub fn scripted(mut self, heard: Vec<String>) -> Outside {
        (self.synth, self.hear) = (Arc::new(voice::tone), voice::scripted_ears(heard));
        self
    }
}

/// Ears on the engine, or none when the app runs without an audio device.
pub fn ears(supervisor: Option<Supervisor>) -> Ears {
    let Some(supervisor) = supervisor else {
        return Arc::new(|_, _| Err(format!("{NO_ENGINE}, so nothing can be heard")));
    };
    Arc::new(move |at, seconds| {
        let heard = supervisor.listen(at, seconds)?;
        let wanted = (seconds * heard.sample_rate as f32) as usize;
        if heard.frames.len() >= wanted {
            return Ok(heard);
        }
        // A track or bus is kept from its first listen: wait for the rest.
        let missing = (wanted - heard.frames.len()) as f32 / heard.sample_rate as f32;
        std::thread::sleep(Duration::from_secs_f32(missing));
        supervisor.listen(at, seconds)
    })
}
