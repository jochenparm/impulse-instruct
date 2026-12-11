//! What the window's browser lists and loads from the sound library: the
//! sounds kept by name and the presets plugins ship with
//! ([`crate::agent::sounds`]).  Listing reads files and loading waits for a
//! plugin to start, so the window does neither on its own thread: it starts
//! a [`Job`] and asks how it went.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use crate::agent::sounds::{Sound, Sounds, Source};
use crate::command::{At, Author, Command, Transaction};
use crate::conductor;
use crate::engine::supervisor::Supervisor;
use crate::model::TrackId;

/// How long a sound's plugin may take to start.
const PLUGIN_START: Duration = Duration::from_secs(15);

/// A sound of the library, as the browser lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub id: String,
    pub sound: Sound,
    /// When it was kept; `None` for a preset a plugin ships with.
    pub kept: Option<SystemTime>,
}

/// Every sound in the library under `home` (`~/.kapellmeister`): the kept
/// ones by id, then each plugin's presets.
pub fn sounds(home: &Path) -> Vec<Listed> {
    let library = Sounds::at(home);
    let listed = library.list().into_iter();
    listed
        .map(|(id, sound)| Listed {
            kept: library.kept_at(&id),
            id,
            sound,
        })
        .collect()
}

/// How a job went; `None` while it runs.
type Outcome = Option<Result<(), String>>;

/// Work the window started: how it went, once it has ended.
#[derive(Clone, Default)]
pub struct Job(Arc<(Mutex<Outcome>, Condvar)>);

impl Job {
    /// `work` on a thread named `name`.
    fn spawn(name: &str, work: impl FnOnce() -> Result<(), String> + Send + 'static) -> Job {
        let job = Job::default();
        let (ends, failed) = (job.clone(), format!("{name} failed"));
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(AssertUnwindSafe(work));
                ends.end(outcome.unwrap_or(Err(failed)));
            });
        if let Err(e) = spawned {
            job.end(Err(format!("cannot start {name}: {e}")));
        }
        job
    }

    fn end(&self, outcome: Result<(), String>) {
        let (cell, ended) = &*self.0;
        *lock(cell) = Some(outcome);
        ended.notify_all();
    }

    /// How it went; `None` while it runs.
    pub fn outcome(&self) -> Outcome {
        lock(&self.0.0).clone()
    }

    /// [`outcome`](Self::outcome), after waiting up to `timeout` for it.
    pub fn wait(&self, timeout: Duration) -> Outcome {
        let (cell, ended) = &*self.0;
        let waited = ended.wait_timeout_while(lock(cell), timeout, |outcome| outcome.is_none());
        let (outcome, _) = waited.unwrap_or_else(PoisonError::into_inner);
        outcome.clone()
    }
}

fn lock<T>(cell: &Mutex<T>) -> MutexGuard<'_, T> {
    cell.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Put the sound `id` into the instrument on `track` of the project of
/// `epoch` (the one the window showed when the user chose the sound), as
/// the user.  The sound's plugin goes onto the track afresh first, one step
/// the user can undo, as an agent's load does: values set by hand on the
/// old instrument would otherwise land on top of the sound.  Nothing
/// happens once another project is open.
pub fn load(
    conductor: &conductor::Handle,
    supervisor: Option<&Supervisor>,
    home: &Path,
    epoch: u64,
    track: TrackId,
    id: &str,
) -> Job {
    let (conductor, supervisor) = (conductor.clone(), supervisor.cloned());
    let (home, id): (PathBuf, String) = (home.into(), id.into());
    Job::spawn("load sound", move || {
        let supervisor = supervisor.ok_or("the app runs without an audio device")?;
        load_now(&conductor, &supervisor, &home, epoch, track, &id)
    })
}

fn load_now(
    conductor: &conductor::Handle,
    supervisor: &Supervisor,
    home: &Path,
    epoch: u64,
    track: TrackId,
    id: &str,
) -> Result<(), String> {
    let (sound, source) = Sounds::at(home).find(id)?;
    let plugin = sound.plugin;
    let afresh = Transaction {
        author: Author::User,
        label: format!("Load {}", sound.name),
        at: At::Now,
        cmds: vec![
            Command::SetInstrument {
                track,
                plugin: None,
            },
            Command::SetInstrument {
                track,
                plugin: Some(plugin.clone()),
            },
        ],
    };
    let answer = conductor.submit_in(epoch, afresh).recv();
    answer
        .map_err(|_| "the conductor has stopped".to_string())?
        .map_err(|refusal| refusal.to_string())?;
    crate::agent::wait_for_instrument(conductor, track, &plugin, PLUGIN_START)?;
    match source {
        Source::State(state) => supervisor.set_state_for(track, &plugin, state, Some(epoch)),
        Source::Preset(preset) => supervisor.load_preset_for(track, &plugin, &preset, Some(epoch)),
    }
}
