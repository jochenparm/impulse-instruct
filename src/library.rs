//! What the window's browser lists, loads and previews from the sound
//! library: the sounds kept by name and the presets plugins ship with
//! ([`crate::agent::sounds`]).  Listing reads files, loading waits for a
//! plugin to start and a preview renders a phrase in a helper, so the
//! window does none of it on its own thread: it starts a [`Job`] and asks
//! how it went.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use crate::agent::sounds::{HEARD, Sound, Sounds, Source, audition_notes};
use crate::command::{At, Author, Command, Transaction};
use crate::conductor;
use crate::engine::bounce::{Audition, Patch, render_audition};
use crate::engine::registry::Registry;
use crate::engine::supervisor::{PluginChange, Supervisor};
use crate::model::{Project, Track, TrackId};

/// How long a sound's plugin may take to start.
const PLUGIN_START: Duration = Duration::from_secs(15);
/// Parts of a preview's waveform.
pub const WAVEFORM: usize = 60;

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

/// How a job went, and what it made; `None` while it runs.
type Outcome<T> = Option<Result<T, String>>;

/// Work the window started: how it went, once it has ended.
pub struct Job<T = ()>(Arc<(Mutex<Outcome<T>>, Condvar)>);

impl<T> Clone for Job<T> {
    fn clone(&self) -> Self {
        Job(self.0.clone())
    }
}

impl<T> Default for Job<T> {
    fn default() -> Self {
        Job(Arc::new((Mutex::new(None), Condvar::new())))
    }
}

impl<T: Clone + Send + 'static> Job<T> {
    /// `work` on a thread named `name`.
    pub(crate) fn spawn(
        name: &str,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Job<T> {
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

    fn end(&self, outcome: Result<T, String>) {
        let (cell, ended) = &*self.0;
        *lock(cell) = Some(outcome);
        ended.notify_all();
    }

    /// How it went; `None` while it runs.
    pub fn outcome(&self) -> Outcome<T> {
        lock(&self.0.0).clone()
    }

    /// [`outcome`](Self::outcome), after waiting up to `timeout` for it.
    pub fn wait(&self, timeout: Duration) -> Outcome<T> {
        let (cell, ended) = &*self.0;
        let waited = ended.wait_timeout_while(lock(cell), timeout, |outcome| outcome.is_none());
        let (outcome, _) = waited.unwrap_or_else(PoisonError::into_inner);
        outcome.clone()
    }
}

fn lock<T>(cell: &Mutex<T>) -> MutexGuard<'_, T> {
    cell.lock().unwrap_or_else(PoisonError::into_inner)
}

// Undo can free a track number. Keep the allocation alive from the painted
// button through a file read and the conductor commit. A rename is harmless.
#[derive(Clone, Debug)]
pub(crate) struct Destination {
    id: TrackId,
    allocation: Arc<()>,
}

impl Destination {
    pub(crate) fn new(track: &Track) -> Self {
        Self {
            id: track.id,
            allocation: track.allocation.clone(),
        }
    }

    pub(crate) fn matches(&self, project: &Project) -> bool {
        project
            .track(self.id)
            .is_some_and(|track| Arc::ptr_eq(&self.allocation, &track.allocation))
    }
}

impl PartialEq for Destination {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.allocation, &other.allocation)
    }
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
    let view = conductor.view();
    let Some(track) = view.session.project.track(track) else {
        let job = Job::default();
        job.end(Err(format!("{track} no longer exists")));
        return job;
    };
    Destination::new(track).load(conductor, supervisor, home, epoch, id)
}

impl Destination {
    /// The Browser supplies the track it displayed, even if a newer view is
    /// already available by the time the worker starts.
    pub(crate) fn load(
        self,
        conductor: &conductor::Handle,
        supervisor: Option<&Supervisor>,
        home: &Path,
        epoch: u64,
        id: &str,
    ) -> Job {
        let (conductor, supervisor) = (conductor.clone(), supervisor.cloned());
        let (home, id): (PathBuf, String) = (home.into(), id.into());
        Job::spawn("load sound", move || {
            let supervisor = supervisor.ok_or("the app runs without an audio device")?;
            load_now(&conductor, &supervisor, &home, epoch, self, &id)
        })
    }
}

fn load_now(
    conductor: &conductor::Handle,
    supervisor: &Supervisor,
    home: &Path,
    epoch: u64,
    destination: Destination,
    id: &str,
) -> Result<(), String> {
    let track = destination.id;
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
    let done = conductor
        .submit_checked(
            epoch,
            afresh,
            "The destination track changed. Choose a track again.",
            move |project| destination.matches(project),
        )
        .recv()
        .map_err(|_| "the conductor has stopped".to_string())?
        .map_err(|refusal| refusal.to_string())?;
    crate::agent::wait_for_instrument(conductor, track, &plugin, PLUGIN_START)?;
    apply_sound(supervisor, epoch, track, &plugin, &done, source)
}

/// Finish the load using the installation receipt. A same-name instrument
/// seen after the wait may already belong to a newer request.
pub(crate) fn apply_sound(
    supervisor: &Supervisor,
    epoch: u64,
    track: TrackId,
    plugin: &str,
    done: &conductor::Done,
    source: Source,
) -> Result<(), String> {
    let instance = done
        .installed_instruments
        .get(&track)
        .cloned()
        .ok_or("The sound's instrument was not installed.")?;
    let change = match source {
        Source::State(state) => PluginChange::State(state),
        Source::Preset(preset) => PluginChange::Preset(preset),
    };
    supervisor.change_instrument(track, plugin, Some(epoch), Some(instance), change)
}

/// What the browser shows and plays of a sound.
#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    /// The sound playing an audition's phrase, at `sample_rate`.
    pub frames: Arc<[[f32; 2]]>,
    pub sample_rate: u32,
    /// How loud it is in each of [`WAVEFORM`] parts, from its start.
    pub waveform: Vec<f32>,
}

/// Render the sound `id` for the browser, as the agents audition a sound
/// they keep: through its plugin in a helper of its own (`helper`), at the
/// engine's `rate`.  Play it with [`crate::engine::preview::Previews`].
pub fn preview(
    registry: &Registry,
    helper: &Path,
    home: &Path,
    id: &str,
    rate: u32,
) -> Job<Preview> {
    let (registry, helper) = (registry.clone(), helper.to_path_buf());
    let (home, id): (PathBuf, String) = (home.into(), id.into());
    Job::spawn("preview sound", move || {
        let (sound, source) = Sounds::at(&home).find(&id)?;
        if registry.get(&sound.plugin).is_none() {
            return Err(format!("{} is not installed here", sound.plugin));
        }
        let patch = match &source {
            Source::State(state) => Patch::State(state),
            Source::Preset(preset) => Patch::Preset(preset),
        };
        let phrase = Audition {
            plugin: &sound.plugin,
            patch,
            effect: None,
        };
        audition(phrase, rate, &helper, &registry)
    })
}

/// Play an instrument's default patch. For an effect, pass the selected
/// track's instrument as the source for a new, independent chain.
pub(crate) fn preview_plugin(
    registry: &Registry,
    helper: &Path,
    key: &str,
    source: Option<&str>,
    rate: u32,
) -> Job<Preview> {
    let (registry, helper) = (registry.clone(), helper.to_path_buf());
    let (key, source) = (key.to_owned(), source.map(str::to_owned));
    Job::spawn("preview plugin", move || {
        let entry = registry
            .get(&key)
            .ok_or_else(|| format!("{key} is not installed here"))?;
        let (plugin, effect) = if entry.desc.is_instrument {
            (key.as_str(), None)
        } else {
            let instrument = source
                .as_deref()
                .ok_or("Select a track with an instrument to preview an effect.")?;
            (instrument, Some(key.as_str()))
        };
        let phrase = Audition {
            plugin,
            patch: Patch::Default,
            effect,
        };
        audition(phrase, rate, &helper, &registry)
    })
}

fn audition(
    phrase: Audition<'_>,
    rate: u32,
    helper: &Path,
    registry: &Registry,
) -> Result<Preview, String> {
    let frames = render_audition(phrase, audition_notes(), HEARD, rate, helper, registry)?;
    Ok(Preview {
        waveform: waveform(&frames, WAVEFORM),
        frames: frames.into(),
        sample_rate: rate,
    })
}

/// The loudest sample in each of `parts` equal parts of `frames`, from
/// their start.
pub fn waveform(frames: &[[f32; 2]], parts: usize) -> Vec<f32> {
    let n = frames.len();
    (0..parts)
        .map(|part| {
            let start = part * n / parts;
            let end = ((part + 1) * n / parts).max(start + 1).min(n);
            let within = frames.get(start..end).unwrap_or_default();
            within
                .iter()
                .fold(0.0f32, |loudest, [l, r]| loudest.max(l.abs()).max(r.abs()))
        })
        .collect()
}
