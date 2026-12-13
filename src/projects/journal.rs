//! Background writer for the open project folder and its Git history.
//!
//! Writes a readable project folder and commits it to `refs/heads/main` of a
//! repository of its own (see [`super::git`]) on one background thread.  The
//! conductor hands over changes without waiting; git errors, a git that hangs
//! or a full disk never block editing, undo, exit or a signal.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};

use super::file::{Content, kept};
use super::folder::{Files, is_local};
use super::git::{Fail, Git, Owner, git_supported, loose_objects, owner, probe};
use super::recovery::{Halt, recover, try_lock_folder, unix_now};
pub use super::recovery::{Recovered, reopen_repo, reopen_repo_with};
use super::sound::{SoundUpdate, StoredSounds};
use crate::command::digest::LogEntry;
use crate::command::{Author, Session};
use crate::conductor::history::Sounds;
use crate::engine::supervisor::{Seed, SettledState};

/// Larger sound edits are grouped at checkpoints, history moves, switches and close.
/// Removing or replacing a plugin also finishes that allocation’s pending sound.
pub const LARGE_STATE_BYTES: usize = 1024 * 1024;
/// Default number of loose objects past which Git packs objects while stopped.
pub const DEFAULT_GC_THRESHOLD: u64 = 2000;
/// Default time one git call may take before it is stopped.
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// More events waiting than this: the edits among them become one commit.
pub const FOLD_AT: usize = 256;
/// Packing may take this long; it also stops for any new event.
const GC_TIMEOUT: Duration = Duration::from_secs(600);
pub(crate) const WRITER_STOPPED: &str = "The project writer stopped. Changes are no longer saved.";
const STATE_POLL: Duration = Duration::from_secs(1);
/// The longest wait between attempts to read back a folder that failed to.
const RETRY_MAX: Duration = Duration::from_secs(60);

/// The stable step and its parent. A sound edit or cursor move also supplies the target sounds.
pub struct JournalStep {
    pub id: u64,
    pub parent: Option<u64>,
    pub sounds: Option<crate::conductor::history::Sounds>,
}

type StepLoaded = Box<dyn FnOnce(Result<crate::conductor::history::Snapshot, String>) + Send>;

pub struct SourceStep {
    pub(crate) id: u64,
    pub(crate) parent: u64,
    pub(crate) done: Box<dyn FnOnce(crate::conductor::history::Snapshot) + Send>,
}

/// Events handed to the journal thread without blocking the caller.
pub enum JournalEvent {
    Landed {
        session: Box<Session>,
        entry: LogEntry,
        /// `Some` when a whole project replaced the session (`open` / `reopen`).
        opened: Option<Vec<Seed>>,
        /// An undo or redo.
        restored: bool,
        step: Option<JournalStep>,
    },
    Transport {
        playing: bool,
    },
    Settled(SettledState),
    Departing {
        extra: SourceStep,
        rev: u64,
        sounds: Receiver<SoundUpdate>,
        deadline: Instant,
    },
    StatesAt(u64, Sender<Result<StoredSounds, String>>),
    Persist {
        session: Box<Session>,
        states: SoundUpdate,
        checkpoint: Option<(String, Author)>,
        reply: Sender<Result<(), String>>,
    },
    Rename(PathBuf, Sender<Result<(), String>>),
    Duplicate {
        session: Box<Session>,
        states: SoundUpdate,
        path: PathBuf,
        reply: Sender<Result<(), String>>,
    },
    ReadForReopen(Sender<Result<Content, String>>),
    History(Sender<Result<Option<super::history::SavedHistory>, String>>),
    LoadStep(u64, StepLoaded),
    Learned(u64, Box<crate::conductor::history::Snapshot>),
    Flush(Sender<Result<(), String>>),
    /// A checkpoint labelled "Close session" (with the states of a revision,
    /// if given), then the thread ends.
    Close {
        last: Option<(u64, Vec<Seed>)>,
        reply: Sender<Result<(), String>>,
    },
}

/// What the journal is doing and whether history is active.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JournalStatus {
    pub dir: PathBuf,
    pub history_enabled: bool,
    pub history_pending: bool,
    pub git_version: Option<(u32, u32)>,
    pub history_off_reason: Option<String>,
    /// Why the journal writes nothing now: a git that gave no answer (until
    /// a commit succeeds again), a folder that could not be read back (until
    /// it can), or a folder that is not the journal's (for this run).
    pub stalled: Option<String>,
    pub last_error: Option<String>,
    pub(super) reopen_required: bool,
    pub head_oid: Option<String>,
    pub committed: u64,
    pub checkpoints: Vec<String>,
    /// Loose objects in the repository when last counted.
    pub loose_objects: u64,
}

/// Settings for [`Journal::start_with`], mainly for tests.
#[derive(Clone, Debug)]
pub struct JournalOpts {
    pub git_bin: PathBuf,
    /// Loose objects past which Git packs objects while stopped and idle.
    pub gc_threshold: u64,
    pub timestamp: Option<u64>,
    pub git_timeout: Duration,
}

impl Default for JournalOpts {
    fn default() -> Self {
        Self {
            git_bin: PathBuf::from("git"),
            gc_threshold: DEFAULT_GC_THRESHOLD,
            timestamp: None,
            git_timeout: DEFAULT_GIT_TIMEOUT,
        }
    }
}

/// Non-blocking handle to the background journal thread.
#[derive(Clone)]
pub struct JournalHandle {
    pub(super) media: Arc<super::media::Pool>,
    tx: Sender<JournalEvent>,
    status: Arc<RwLock<JournalStatus>>,
    recovered: Arc<OnceLock<Option<Arc<Recovered>>>>,
    cancelled: Arc<AtomicBool>,
    /// Disconnected once the thread has ended.
    done: Receiver<()>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
}

pub struct Journal;

impl Journal {
    /// Start the background journal on `dir` using system `git`.
    pub fn start(dir: PathBuf) -> JournalHandle {
        Self::start_with(dir, JournalOpts::default())
    }

    /// Start the background journal on `dir` with explicit options.  Only
    /// the folder's owner and its lock are looked at here; git and the
    /// reading back run on the journal thread.
    pub fn start_with(dir: PathBuf, opts: JournalOpts) -> JournalHandle {
        Self::launch(dir.clone(), opts, None).unwrap_or_else(|why| {
            log::warn!("journal: {why}");
            dormant_handle(dir, why)
        })
    }

    pub(super) fn stage(
        dir: PathBuf,
        initial: &Content,
        label: &str,
    ) -> Result<JournalHandle, String> {
        Self::launch(dir, JournalOpts::default(), Some((initial, label)))
    }

    fn launch(
        dir: PathBuf,
        opts: JournalOpts,
        initial: Option<(&Content, &str)>,
    ) -> Result<JournalHandle, String> {
        if let Owner::Foreign(why) = owner(&dir) {
            return Err(why);
        }
        let lock = try_lock_folder(&dir)?;
        let staged = initial.is_some();
        let status = Arc::new(RwLock::new(JournalStatus {
            dir: dir.clone(),
            history_pending: staged,
            ..JournalStatus::default()
        }));
        let (tx, rx) = unbounded();
        let (done_tx, done) = bounded::<()>(0);
        let recovered = Arc::new(OnceLock::new());
        let cancelled = Arc::new(AtomicBool::new(false));
        let media = Arc::new(super::media::Pool::default());
        let mut worker = Worker {
            media: media.clone(),
            pending_steps: Default::default(),
            live_step: None,
            resume: Resume::Automatic,
            catalog: Default::default(),
            git: Git {
                bin: opts.git_bin.clone(),
                dir,
                timeout: opts.git_timeout,
                cancelled: cancelled.clone(),
            },
            opts,
            history_enabled: false,
            status: status.clone(),
            recovered_cell: recovered.clone(),
            recovered: false,
            read_only: false,
            reopening: false,
            retry_at: Instant::now(),
            retry_wait: STATE_POLL,
            missed: Vec::new(),
            prev_files: Files::new(),
            known: StoredSounds::default(),
            committed_states: Sounds::default(),
            states_given: false,
            opened_early: false,
            head_oid: None,
            playing: false,
            gc_due: true,
            last_session: None,
            last_rev: 0,
            deferred: None,
        };
        if let Some((content, label)) = initial {
            worker.prev_files = super::folder::files(content)?;
            super::transaction::stage_first(&worker.git, &worker.prev_files, &own_entry(0, label))?;
        }
        let worker = std::thread::Builder::new()
            .name("journal".into())
            .spawn(move || {
                let _done = done_tx;
                worker.run(rx, lock, staged);
            })
            .map_err(|e| format!("failed to spawn journal thread: {e}"))?;
        Ok(JournalHandle {
            media,
            tx,
            status,
            recovered,
            cancelled,
            done,
            worker: Arc::new(Mutex::new(Some(worker))),
        })
    }
}

impl JournalHandle {
    pub(super) fn check_running(&self) -> Result<(), String> {
        if self.done.try_recv() == Err(crossbeam_channel::TryRecvError::Disconnected) {
            Err(WRITER_STOPPED.into())
        } else {
            Ok(())
        }
    }

    pub fn sender(&self) -> Sender<JournalEvent> {
        self.tx.clone()
    }

    pub(super) fn history(&self) -> Result<Option<super::history::SavedHistory>, String> {
        let (reply, rx) = bounded(1);
        self.tx
            .send(JournalEvent::History(reply))
            .map_err(|_| WRITER_STOPPED.to_owned())?;
        rx.recv().map_err(|_| WRITER_STOPPED.to_owned())?
    }

    pub(super) fn read_for_reopen(&self) -> Result<Content, String> {
        let (reply, result) = bounded(1);
        self.tx
            .send(JournalEvent::ReadForReopen(reply))
            .map_err(|_| WRITER_STOPPED.to_owned())?;
        result
            .recv_timeout(DEFAULT_GIT_TIMEOUT)
            .map_err(|e| e.to_string())?
    }

    pub(super) fn states_at(&self, revision: u64) -> Result<StoredSounds, String> {
        let (reply, result) = bounded(1);
        self.tx
            .send(JournalEvent::StatesAt(revision, reply))
            .map_err(|e| e.to_string())?;
        result
            .recv_timeout(DEFAULT_GIT_TIMEOUT)
            .map_err(|e| e.to_string())?
    }

    pub(super) fn rename_to(&self, path: &std::path::Path) -> Result<(), String> {
        let (reply, result) = bounded(1);
        self.tx
            .send(JournalEvent::Rename(path.to_owned(), reply))
            .map_err(|e| e.to_string())?;
        result.recv().map_err(|e| e.to_string())?
    }

    pub fn status(&self) -> JournalStatus {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// What was read back from the folder, once the journal thread has
    /// (after a [`flush`](Self::flush), say).
    pub fn recovered(&self) -> Option<Arc<Recovered>> {
        self.recovered.get().cloned().flatten()
    }

    /// Wait up to `timeout` for every event before this one to be handled;
    /// the journal's error or stall, if it has one.
    pub fn flush(&self, timeout: Duration) -> Result<(), String> {
        let (reply, rx) = bounded(1);
        if self.tx.send(JournalEvent::Flush(reply)).is_err() {
            return self.status().stalled.map_or(Ok(()), Err);
        }
        rx.recv_timeout(timeout)
            .map_err(|_| "journal flush timed out".to_string())?
    }

    /// Commit what was held back (plugin states over 1 MiB; `last`, the
    /// states of a revision, if the journal is at that revision) and stop
    /// the thread. A writer still busy at the deadline keeps its folder lock.
    pub fn close(&self, last: Option<(u64, Vec<Seed>)>, timeout: Duration) {
        if let Err(why) = self.finish(last, timeout) {
            let _ = self.done.recv_timeout(Duration::from_millis(200));
            log::warn!("project at close: {why}");
        }
    }

    pub(super) fn finish(
        &self,
        last: Option<(u64, Vec<Seed>)>,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let (reply, answer) = bounded(1);
        let result = self
            .tx
            .send(JournalEvent::Close { last, reply })
            .map_err(|_| "The project writer stopped".to_owned())
            .and_then(|_| {
                answer
                    .recv_timeout(timeout)
                    .map_err(|e| format!("The project writer did not close: {e}"))
            });
        if result.is_err() {
            self.cancelled.store(true, Ordering::Release);
        }
        if self
            .done
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            != Err(RecvTimeoutError::Disconnected)
        {
            return Err("The project writer is still closing".into());
        }
        if let Some(worker) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            worker
                .join()
                .map_err(|_| "The project writer stopped unexpectedly".to_owned())?;
        }
        result?
    }
}

fn dormant_handle(dir: PathBuf, reason: String) -> JournalHandle {
    let (tx, _rx) = unbounded();
    let (_, done) = bounded(0);
    let status = Arc::new(RwLock::new(JournalStatus {
        dir,
        history_off_reason: Some(reason.clone()),
        stalled: Some(reason),
        ..JournalStatus::default()
    }));
    JournalHandle {
        media: Arc::default(),
        tx,
        status,
        recovered: Arc::new(OnceLock::new()),
        cancelled: Arc::new(AtomicBool::new(true)),
        done,
        worker: Arc::new(Mutex::new(None)),
    }
}

enum QueuedWrite {
    Step(QueuedStep),
    Learned(u64, Box<crate::conductor::history::Snapshot>),
}

enum Resume {
    Automatic,
    /// The folder is frozen at this step while the conductor can keep editing.
    Blocked {
        base: Option<u64>,
    },
    OnOpen,
}

struct QueuedStep {
    step: JournalStep,
    entry: LogEntry,
    // Models share their tracks and clips. Ordinary edits also share the committed sounds.
    session: Box<Session>,
    states: Sounds,
    restored: bool,
    opening: bool,
}

struct Worker {
    media: Arc<super::media::Pool>,
    pending_steps: std::collections::VecDeque<QueuedWrite>,
    live_step: Option<u64>,
    resume: Resume,
    catalog: super::history::Catalog,
    git: Git,
    opts: JournalOpts,
    history_enabled: bool,
    status: Arc<RwLock<JournalStatus>>,
    recovered_cell: Arc<OnceLock<Option<Arc<Recovered>>>>,
    /// The folder was read back; nothing is written before.
    recovered: bool,
    /// This writer cannot adopt the folder in its current session.
    read_only: bool,
    reopening: bool,
    retry_at: Instant,
    retry_wait: Duration,
    /// Edits that landed before the folder was read back.
    missed: Vec<LogEntry>,
    prev_files: Files,
    /// Every plugin's state as last known.
    known: StoredSounds,
    /// The states the folder holds: large ones lag until a checkpoint.
    committed_states: Sounds,
    /// States came with an event before the folder was read back.
    states_given: bool,
    /// A project was opened before the folder was read back.
    opened_early: bool,
    head_oid: Option<String>,
    playing: bool,
    /// Loose objects should be counted when next idle and stopped.
    gc_due: bool,
    last_session: Option<Session>,
    last_rev: u64,
    /// An event taken from the queue while folding, handled next.
    deferred: Option<JournalEvent>,
}

impl Worker {
    fn run(mut self, rx: Receiver<JournalEvent>, lock: std::fs::File, mut staged: bool) {
        if !staged {
            self.open();
        }
        let mut close_reply = None;
        while !self.git.cancelled.load(Ordering::Acquire) {
            let ev = match self.deferred.take() {
                Some(ev) => ev,
                None => match rx.recv_timeout(STATE_POLL) {
                    Ok(ev) => ev,
                    Err(RecvTimeoutError::Timeout) => {
                        if !staged {
                            self.idle(&rx);
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };
            // A staged folder has no prior history. Let installation inspect
            // and rename it before Git starts on Open or an explicit flush.
            if staged && matches!(ev, JournalEvent::Landed { .. } | JournalEvent::Flush(_)) {
                staged = false;
                self.open();
            }
            self.check_history();
            match ev {
                JournalEvent::Landed {
                    session,
                    entry,
                    opened,
                    restored,
                    mut step,
                } => {
                    if opened.is_some() && self.reopening {
                        // Only the conductor’s accepted Open can resume this suspended writer.
                        self.reopening = false;
                        self.resume = Resume::Automatic;
                        self.read_only = false;
                        self.last_session = None;
                        self.missed.clear();
                        self.pending_steps.clear();
                        self.status
                            .write()
                            .unwrap_or_else(|e| e.into_inner())
                            .reopen_required = false;
                        self.record_outcome(Ok(()));
                    }
                    let opening = opened.is_some();
                    if step.is_none() && (opening || restored) {
                        // History moves on: what was held back is kept first.
                        self.commit_all("Keep plugin sounds");
                    }
                    if opened.is_none() {
                        self.retain_sounds(&session.project);
                    }
                    if let Some(states) = opened {
                        self.known.deferred.clear();
                        self.known.cleared.clear();
                        self.known.states = kept(&session.project, &states);
                        self.committed_states
                            .replace_stored(self.known.states.clone());
                        self.states_given = true;
                        self.opened_early |= !self.recovered;
                    }
                    if let Some(sounds) = step.as_mut().and_then(|step| step.sounds.take()) {
                        self.known = StoredSounds::default();
                        for seed in sounds.seeds() {
                            self.known.set(seed);
                        }
                        self.committed_states = sounds.stored();
                        self.states_given = true;
                    }
                    self.playing = session.perf.playing;
                    self.last_rev = entry.rev;
                    self.last_session = Some(*session);
                    self.live_step = step.as_ref().map(|s| s.id);
                    if let Some(step) = step.filter(|_| self.tracks_steps()) {
                        self.record_step(step, entry, opening, restored);
                    } else {
                        let mut entries = vec![entry];
                        if rx.len() >= FOLD_AT {
                            self.fold(&rx, &mut entries);
                        }
                        self.commit_landed(entries);
                    }
                }
                JournalEvent::Transport { playing } => self.playing = playing,
                JournalEvent::Settled(event) => self.settled(event),
                JournalEvent::Departing {
                    extra,
                    rev,
                    sounds,
                    deadline,
                } => {
                    if rev == self.last_rev
                        && let Some(source) = &self.last_session
                        && let Ok(update) = sounds.recv_deadline(deadline)
                    {
                        let previous = self.known.states.clone();
                        update.apply(&source.project, &mut self.known);
                        if self.known.states != previous {
                            let snapshot = crate::conductor::history::Snapshot::new(
                                source.project.clone(),
                                self.known.states.clone(),
                            );
                            if self.tracks_steps() && self.live_step == Some(extra.parent) {
                                let step = JournalStep {
                                    id: extra.id,
                                    parent: Some(extra.parent),
                                    sounds: None,
                                };
                                self.committed_states
                                    .replace_stored(self.known.states.clone());
                                self.record_step(
                                    step,
                                    own_entry(rev, "Capture plugin sounds"),
                                    false,
                                    false,
                                );
                            }
                            (extra.done)(snapshot);
                        }
                        self.states_given = true;
                    }
                }

                JournalEvent::StatesAt(rev, reply) => {
                    let result = if rev == self.last_rev {
                        let mut sounds = self.known.clone();
                        sounds.include_deferred();
                        Ok(sounds)
                    } else {
                        Err("The project changed during capture".into())
                    };
                    let _ = reply.send(result);
                }
                JournalEvent::Persist {
                    session,
                    states,
                    checkpoint,
                    reply,
                } => {
                    let result = self.persist(&session, states, checkpoint);
                    let _ = reply.send(result);
                }
                JournalEvent::Rename(path, reply) => {
                    let result = self.outcome().and_then(|_| {
                        let _idle = self.git.wait_for_orphans().map_err(String::from)?;
                        super::recovery::rename_new(&self.git.dir, &path)?;
                        self.git.dir = path.clone();
                        self.status.write().unwrap_or_else(|e| e.into_inner()).dir = path;
                        super::recovery::sync_dir(
                            self.git.dir.parent().expect("project folder parent"),
                        )
                        .map_err(|e| e.to_string())
                    });
                    let _ = reply.send(result);
                }
                JournalEvent::Duplicate {
                    session,
                    states,
                    path,
                    reply,
                } => {
                    let result = self.duplicate(&session, states, &path);
                    let _ = reply.send(result);
                }
                JournalEvent::History(reply) => {
                    let result = if self.history_enabled && (self.writable() || self.reopening) {
                        Ok(self.catalog.opened())
                    } else {
                        Ok(None)
                    };
                    let _ = reply.send(result);
                }
                JournalEvent::Learned(id, snapshot) => {
                    self.enqueue(QueuedWrite::Learned(id, snapshot));
                }
                JournalEvent::LoadStep(id, done) => {
                    done(if self.history_enabled {
                        self.catalog
                            .snapshot(&self.git, id)
                            .map(|mut snapshot| {
                                self.media.hydrate(&mut snapshot.project, &self.git.dir);
                                snapshot
                            })
                            .map_err(String::from)
                    } else {
                        Err("Project history is unavailable".into())
                    });
                }
                JournalEvent::ReadForReopen(reply) => {
                    let result = self.read_for_reopen();
                    let _ = reply.send(result);
                }
                JournalEvent::Flush(reply) => {
                    let _ = reply.send(self.outcome());
                }
                JournalEvent::Close { last, reply } => {
                    if let Some((rev, states)) = last {
                        self.take_states(rev, states);
                    }
                    self.commit_all("Close session");
                    close_reply = Some(reply);
                    break;
                }
            }
            self.maybe_gc(&rx);
        }
        // A fork can keep this open file description alive after the thread exits.
        // Unlock after the last write and before confirming Close.
        let released = lock
            .unlock()
            .map_err(|why| format!("Could not release the project folder lock: {why}"));
        if let Some(reply) = close_reply {
            let _ = reply.send(self.outcome().and(released));
        } else if let Err(why) = released {
            log::warn!("journal: {why}");
        }
    }

    /// Probe git and read the folder back.
    fn open(&mut self) {
        let cancelled = self.git.cancelled.clone();
        let stop = move || cancelled.load(Ordering::Acquire);
        let probed = probe(&self.opts.git_bin, self.opts.git_timeout, &stop);
        let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
        match probed {
            Ok(ver) if git_supported(ver) => {
                self.history_enabled = true;
                status.git_version = Some(ver);
            }
            Ok(ver) => {
                let why = format!(
                    "git {}.{} is older than {}.{}; folder will be written without history",
                    ver.0,
                    ver.1,
                    super::git::MIN_GIT_VERSION.0,
                    super::git::MIN_GIT_VERSION.1
                );
                log::warn!("journal: {why}");
                status.git_version = Some(ver);
                status.history_off_reason = Some(why);
            }
            Err(why) => {
                let why = format!("{why}; folder will be written without history");
                log::warn!("journal: {why}");
                status.history_off_reason = Some(why);
            }
        }
        status.history_enabled = self.history_enabled;
        status.history_pending &= self.history_enabled;
        drop(status);
        self.try_recover();
    }

    fn try_recover(&mut self) {
        match recover(&self.git, self.history_enabled) {
            Ok((rec, files)) => {
                if !self.prev_files.is_empty() && self.check_live_model(&files).is_err() {
                    return;
                }
                self.prev_files = files;
                if let Err(fail) =
                    self.load_catalog(rec.as_ref().and_then(|r| r.head_oid.as_deref()))
                {
                    self.record_outcome(Err(fail));
                    return;
                }
                self.adopt(rec);
            }
            Err(Halt::Foreign(why)) => {
                log::warn!("journal: {why}; the journal leaves it alone");
                self.read_only = true;
                self.status
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .stalled = Some(why);
            }
            Err(Halt::Failed(why)) => {
                let why = format!(
                    "{} could not be read back ({why}); nothing is written until it can",
                    self.git.dir.display()
                );
                log::warn!("journal: {why}");
                self.status
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .stalled = Some(why);
                self.retry_at = Instant::now() + self.retry_wait;
                self.retry_wait = (self.retry_wait * 2).min(RETRY_MAX);
            }
        }
    }

    fn load_catalog(&mut self, head: Option<&str>) -> Result<(), Fail> {
        self.catalog = if let Some(head) = head {
            super::history::Catalog::read(&self.git, head)?
        } else {
            Default::default()
        };
        Ok(())
    }

    fn record_step(&mut self, step: JournalStep, entry: LogEntry, opening: bool, restored: bool) {
        let session = self.last_session.as_ref().expect("landed session");
        self.enqueue(QueuedWrite::Step(QueuedStep {
            step,
            entry,
            opening,
            restored,
            session: Box::new(session.clone()),
            states: self.committed_states.clone(),
        }));
    }

    fn enqueue(&mut self, write: QueuedWrite) {
        self.pending_steps.push_back(write);
        if self.writable() {
            let result = self.drain_steps();
            self.record_outcome(result);
        }
    }

    fn drain_steps(&mut self) -> Result<(), Fail> {
        while let Some(mut pending) = self.pending_steps.pop_front() {
            let outcome = match self.write_queued(&mut pending) {
                Err(Fail::Unavailable(why)) if self.history_enabled => {
                    self.history_off(why);
                    self.write_queued(&mut pending)
                }
                outcome => outcome,
            };
            if let Err(why) = outcome {
                self.pending_steps.push_front(pending);
                return Err(why);
            }
        }
        Ok(())
    }

    fn write_queued(&mut self, pending: &mut QueuedWrite) -> Result<(), Fail> {
        if !self.writable() {
            return Err("The project is waiting for recovery".to_owned().into());
        }
        self.retry_pending()?;
        match pending {
            QueuedWrite::Step(step) => self.write_step(step),
            QueuedWrite::Learned(id, snapshot) => self.write_learned(*id, snapshot),
        }
    }

    fn write_learned(
        &mut self,
        id: u64,
        snapshot: &crate::conductor::history::Snapshot,
    ) -> Result<(), Fail> {
        super::media::save_recordings(&self.git.dir, &snapshot.project)?;
        let mut states = snapshot.sounds.seeds();
        // An explicitly empty engine sound clears the state file.
        states.retain(|(_, _, bytes)| !bytes.is_empty());
        let mut effective =
            super::folder::files(&Content::of(&snapshot.project, &Default::default(), states))?;
        let timestamp = self.opts.timestamp.unwrap_or_else(unix_now);
        let entry = own_entry(snapshot.project.rev, "Plugin starting state");
        if !self.history_enabled {
            if self.live_step != Some(id) {
                return Ok(());
            }
            effective.extend(
                self.prev_files
                    .iter()
                    .filter(|(p, _)| is_local(p) && p.as_str() != super::baseline::FILE)
                    .map(|(p, b)| (p.clone(), b.clone())),
            );
            let result = super::transaction::write_offline(
                &self.git,
                &self.prev_files,
                &effective,
                &entry,
                timestamp,
                id,
            );
            if result.is_ok() || super::transaction::has_pending(&self.git.dir)? {
                self.prev_files = effective;
            }
            return result;
        }
        let oid = self.catalog.oid(id)?.to_owned();
        let original = self.git.read_tree(&oid)?;
        let replaces = self.catalog.before_images.contains(&oid);
        let Some(bytes) = super::baseline::between(&original, &effective, replaces)? else {
            return Ok(());
        };
        if self.catalog.cursor != Some(id) {
            // A large previous sound may become durable after a different edit has landed.
            self.git.store_before_image(&oid, bytes)?;
            self.catalog.before_images.insert(oid);
            return Ok(());
        }
        let mut next = effective;
        next.extend(
            self.prev_files
                .iter()
                .filter(|(p, _)| is_local(p))
                .map(|(p, b)| (p.clone(), b.clone())),
        );
        next.insert(super::baseline::FILE.into(), bytes);
        let result = super::transaction::write_step(
            &self.git,
            &self.prev_files,
            &next,
            self.head_oid.as_deref(),
            &entry,
            timestamp,
            super::transaction::StepWrite::Learned { id },
        );
        if result.is_ok() || super::transaction::has_pending(&self.git.dir)? {
            self.prev_files = next;
        }
        let oid = result?.ok_or("Missing plugin starting state".to_owned())?;
        self.catalog.before_images.insert(oid);
        Ok(())
    }

    fn write_step(&mut self, pending: &mut QueuedStep) -> Result<(), Fail> {
        use super::transaction::StepWrite;
        let QueuedStep {
            step,
            entry,
            session,
            states,
            restored,
            opening,
        } = pending;
        let restored = *restored;
        // A step from the plain-folder session can still be in the conductor's memory
        // after Git resumes. Preserve that snapshot in the folder until a fresh Open
        // installs IDs from the complete durable history.
        if self.history_enabled && self.catalog.cursor != Some(step.id) {
            let known = self.catalog.oid(step.id).is_ok();
            if restored != known {
                self.suspend_history_until_open();
            }
        }
        if self.history_enabled && self.catalog.cursor == Some(step.id) {
            return Ok(());
        }
        // Never publish a reference until its take has reached durable storage.
        super::media::save_recordings(&self.git.dir, &session.project)?;
        let content = Content::of(&session.project, &session.perf, states.seeds());
        let mut next = super::folder::files(&content)?;
        if !self.history_enabled {
            let write = super::transaction::write_offline(
                &self.git,
                &self.prev_files,
                &next,
                entry,
                self.opts.timestamp.unwrap_or_else(unix_now),
                step.id,
            );
            if write.is_ok() || super::transaction::has_pending(&self.git.dir)? {
                self.prev_files = next;
            }
            return write;
        }
        if *opening && step.parent.is_none() {
            step.parent = self.catalog.cursor;
        }
        let mut choices = std::collections::BTreeMap::new();
        let operation = if restored {
            let target = self.catalog.oid(step.id)?.to_owned();
            choices = self.catalog.choices_at(step.id);
            let from = self
                .catalog
                .cursor
                .ok_or("Missing source step".to_owned())?;
            // The checked commit supplies the durable project. Live performance is local.
            let tracked = self.catalog.files(&self.git, step.id)?;
            next.retain(|p, _| is_local(p));
            next.extend(tracked);
            StepWrite::Move {
                id: step.id,
                target,
                keep: self.catalog.leaf(from).then_some(from),
                choices: choices.clone(),
            }
        } else {
            if step.parent != self.catalog.cursor {
                return Err("The cursor's durable parent changed".to_owned().into());
            }
            StepWrite::Land {
                id: step.id,
                parent: step.parent,
            }
        };
        let write = super::transaction::write_step(
            &self.git,
            &self.prev_files,
            &next,
            self.head_oid.as_deref(),
            entry,
            self.opts.timestamp.unwrap_or_else(unix_now),
            operation,
        );
        if write.is_ok() || super::transaction::has_pending(&self.git.dir)? {
            self.prev_files = next;
        }
        match write {
            Ok(Some(oid)) => {
                self.head_oid = Some(oid.clone());
                if restored {
                    self.catalog.moved(step.id, choices);
                } else {
                    self.catalog.insert(
                        step.id,
                        step.parent,
                        oid,
                        entry.author.clone(),
                        entry.label.clone(),
                        entry.rev,
                    );
                }
                self.gc_due = true;
                if !restored {
                    self.status
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .committed += 1;
                }
                Ok(())
            }
            Err(why) => Err(why),
            Ok(None) => Err("Missing durable history step".to_owned().into()),
        }
    }

    /// Continue from what was read back, then commit what landed meanwhile.
    fn adopt(&mut self, rec: Option<Recovered>) {
        if let Some(rec) = &rec {
            self.head_oid = rec.head_oid.clone();
            // What the folder holds, unless a project opened meanwhile.
            if !self.opened_early {
                self.committed_states
                    .replace_stored(rec.content.states.clone());
            }
            if !self.states_given {
                self.known.states = rec.content.states.clone();
            }
        }
        if self.history_enabled && self.head_oid.is_some() {
            match self.git.checkpoints() {
                Ok(names) => {
                    self.status
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .checkpoints = names
                }
                Err(fail) => {
                    self.record_outcome(Err(fail));
                    return;
                }
            }
        }
        self.recovered = true;
        let _ = self.recovered_cell.set(rec.map(Arc::new));
        {
            let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
            status.stalled = None;
            status.history_pending = false;
            status.head_oid = self.head_oid.clone();
        }
        let missed = std::mem::take(&mut self.missed);
        if !missed.is_empty() {
            self.commit_landed(missed);
        }
        if !self.pending_steps.is_empty() {
            let result = self.drain_steps();
            self.record_outcome(result);
        }
    }

    /// Take the plain edits waiting behind the first into `entries`; an
    /// undo, redo, open or any other event ends the fold.
    fn fold(&mut self, rx: &Receiver<JournalEvent>, entries: &mut Vec<LogEntry>) {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                JournalEvent::Landed {
                    session,
                    entry,
                    opened: None,
                    restored: false,
                    step: None,
                } => {
                    self.retain_sounds(&session.project);
                    self.playing = session.perf.playing;
                    self.last_rev = entry.rev;
                    self.last_session = Some(*session);
                    entries.push(entry);
                }
                JournalEvent::Transport { playing } => self.playing = playing,
                other => {
                    self.deferred = Some(other);
                    break;
                }
            }
        }
    }

    /// Commit the session with `entries` (folded into one when several).
    fn commit_landed(&mut self, mut entries: Vec<LogEntry>) {
        let Some(session) = self.last_session.clone() else {
            return;
        };
        let committed = kept(&session.project, &self.committed_states.seeds());
        self.known.states = kept(&session.project, &self.known.states);
        self.committed_states
            .replace_stored(pick_states(&committed, &self.known.states, false));
        let entry = match entries.len() {
            1 => entries.remove(0),
            _ => fold_entries(&entries),
        };
        self.commit(&session, &entry);
    }

    /// The states of revision `rev`, if they are the session's.
    fn take_states(&mut self, rev: u64, states: Vec<Seed>) {
        match &self.last_session {
            Some(session) if rev == self.last_rev => {
                self.known.deferred.clear();
                self.known.cleared.clear();
                self.known.states = kept(&session.project, &states);
                self.states_given = true;
            }
            _ => log::info!(
                "journal: plugin states of revision {rev} ignored at {}",
                self.last_rev
            ),
        }
    }

    /// Commit every known state, those over 1 MiB included, if any differs.
    fn commit_all(&mut self, label: &str) {
        let Some(session) = self.last_session.clone() else {
            return;
        };
        self.known.include_deferred();
        let stored = self.committed_states.seeds();
        let all = pick_states(&stored, &self.known.states, true);
        if all == stored {
            return;
        }
        self.committed_states.replace_stored(all);
        self.commit(&session, &own_entry(self.last_rev, label));
    }

    fn idle(&mut self, rx: &Receiver<JournalEvent>) {
        self.check_history();
        if !self.recovered && !self.read_only && Instant::now() >= self.retry_at {
            self.try_recover();
        }
        self.maybe_gc(rx);
    }

    fn retain_sounds(&mut self, project: &crate::model::Project) {
        if let Some(previous) = &self.last_session {
            let before = crate::engine::supervisor::all_slots(&previous.project);
            let after = crate::engine::supervisor::all_slots(project);
            let belongs = |slot: &_, plugin: &String| {
                before
                    .get(slot)
                    .is_some_and(|owner| owner.1 == plugin && Some(owner) == after.get(slot))
            };
            self.known
                .cleared
                .retain(|slot, plugin| belongs(slot, plugin));
            self.known
                .deferred
                .retain(|slot, (plugin, _)| belongs(slot, plugin));
            self.known.states.retain(|s| belongs(&s.0, &s.1));
            self.committed_states.keep(&previous.project, project);
        }
    }

    fn settled(&mut self, event: SettledState) {
        let Some(session) = &self.last_session else {
            return;
        };
        let Some(bytes) = event.bytes else {
            if let Some(deferred) = event.deferred {
                self.known.cleared.remove(&event.slot);
                self.known
                    .deferred
                    .insert(event.slot, (event.plugin, deferred));
            } else {
                self.known.deferred.remove(&event.slot);
            }
            return;
        };
        self.known.set((event.slot, event.plugin, bytes));
        self.states_given = true;
        let stored = self.committed_states.seeds();
        let next = pick_states(&stored, &self.known.states, false);
        if next != stored {
            self.committed_states.replace_stored(next);
            self.commit(
                &session.clone(),
                &own_entry(self.last_rev, "Update plugin sounds"),
            );
        }
    }

    /// Pack the repository once enough loose objects gathered, only while
    /// stopped and with nothing waiting; any new event stops it again.
    fn maybe_gc(&mut self, rx: &Receiver<JournalEvent>) {
        if !self.gc_due || !self.history_enabled || !self.writable() || self.playing {
            return;
        }
        if !rx.is_empty() {
            return;
        }
        self.gc_due = false;
        let loose = loose_objects(&self.git.dir);
        self.status
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .loose_objects = loose;
        if !should_gc(self.playing, loose, self.opts.gc_threshold) {
            return;
        }
        // Full gc writes the machine name into gc.pid. Packing directly also keeps
        // unreachable objects available when a pending user edit interrupts maintenance.
        let cmd = self.git.command(&["repack", "-A", "-d", "-q"]);
        match self.git.call(cmd, None, GC_TIMEOUT, &|| !rx.is_empty()) {
            Ok(_) => {
                self.status
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .loose_objects = loose_objects(&self.git.dir);
            }
            // It made way: again once idle and stopped.
            Err(Fail::Stopped) => self.gc_due = true,
            Err(Fail::Unavailable(why)) => self.history_off(why),
            Err(fail) => self.record_outcome(Err(fail)),
        }
    }

    fn writable(&self) -> bool {
        self.recovered && !self.read_only && !matches!(self.resume, Resume::Blocked { .. })
    }

    fn tracks_steps(&self) -> bool {
        // A newly opened project already allocates step IDs while its root retries.
        (self.recovered || self.opened_early)
            && !self.read_only
            && (self.history_enabled || matches!(self.resume, Resume::Blocked { .. }))
    }

    fn outcome(&self) -> Result<(), String> {
        let status = self.status.read().unwrap_or_else(|e| e.into_inner());
        match (&status.stalled, &status.last_error) {
            (Some(why), _) | (None, Some(why)) => Err(why.clone()),
            (None, None) => Ok(()),
        }
    }

    fn commit(&mut self, session: &Session, entry: &LogEntry) {
        if !self.writable() {
            if !self.read_only {
                self.missed.push(entry.clone());
            }
            return;
        }
        let res = self.commit_session(session, entry);
        self.record_outcome(res);
    }

    fn record_outcome(&self, res: Result<(), Fail>) {
        let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
        match res {
            Ok(()) => {
                status.last_error = None;
                status.stalled = None;
                status.head_oid = self.head_oid.clone();
            }
            Err(Fail::Stopped) => {}
            Err(Fail::Stalled(why)) => {
                log::error!("journal: {why}");
                status.stalled = Some(why.clone());
                status.last_error = Some(why);
            }
            Err(Fail::Error(why) | Fail::Unavailable(why)) => {
                log::error!("journal: {why}");
                status.last_error = Some(why);
            }
        }
    }

    fn read_for_reopen(&mut self) -> Result<Content, String> {
        self.reopening = false;
        let available = if self.history_enabled {
            None
        } else {
            probe(&self.git.bin, self.git.timeout, &|| {
                self.git.cancelled.load(Ordering::Acquire)
            })
            .ok()
            .filter(|v| git_supported(*v))
        };
        let enabled = self.history_enabled || available.is_some();
        let (snapshot, files) = recover(&self.git, enabled).map_err(String::from)?;
        let saved = snapshot.ok_or("The project folder has no saved state")?;
        if enabled {
            let checkpoints = self.git.checkpoints().map_err(String::from)?;
            self.catalog = if let Some(head) = &saved.head_oid {
                super::history::Catalog::read(&self.git, head)?
            } else {
                Default::default()
            };
            let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
            status.checkpoints = checkpoints;
            status.history_enabled = true;
            status.history_off_reason = None;
            if let Some(version) = available {
                status.git_version = Some(version);
            }
        }
        self.history_enabled = enabled;
        self.prev_files = files;
        self.head_oid = saved.head_oid;
        self.reopening = true;
        Ok(saved.content)
    }

    fn duplicate(
        &mut self,
        session: &Session,
        states: SoundUpdate,
        path: &std::path::Path,
    ) -> Result<(), String> {
        states.apply(&session.project, &mut self.known);
        let mut files = super::folder::files(&Content::of(
            &session.project,
            &session.perf,
            self.known.states.clone(),
        ))?;
        super::baseline::retain_at_cursor(&self.prev_files, &mut files)?;
        if !self.read_only && owner(&self.git.dir) == Owner::Journal {
            // The captured model can still be rescued if the outgoing folder refuses a write.
            let _ = self.persist(session, SoundUpdate::Stored, None);
        }
        let idle = self.git.wait_for_orphans().map_err(String::from)?;
        super::recovery::duplicate_folder(&self.git.dir, path, &files)?;
        // A rescued copy must include takes the outgoing journal could not save.
        super::media::copy_recordings(path, &session.project)?;
        drop(idle);
        let copy = Git {
            dir: path.to_owned(),
            ..self.git.clone()
        };
        match owner(path) {
            Owner::Journal => {}
            Owner::Foreign(why) => return Err(why),
            Owner::Unfinished => return Err("The project's Git history is incomplete".into()),
        }
        let has_git = super::recovery::file_type(&path.join(".git"))?.is_some();
        if self.head_oid.is_some() && !has_git {
            return Err("The project's Git history is missing".into());
        }
        if has_git {
            super::recovery::atomic_write(&path.join(".git/HEAD"), b"ref: refs/heads/main\n")
                .map_err(|why| why.to_string())?;
        }
        if has_git && !self.history_enabled {
            let entry = own_entry(session.project.rev, "Duplicate project");
            let offline = serde_json::to_vec(&entry).map_err(|why| why.to_string())?;
            super::recovery::atomic_write(&path.join(super::transaction::OFFLINE), &offline)
                .map_err(|why| why.to_string())?;
        }
        if has_git && self.history_enabled {
            let Some(head) = copy.main().map_err(String::from)? else {
                return if self.head_oid.is_some() {
                    Err("The project's Git branch is missing".into())
                } else {
                    Ok(())
                };
            };
            // The copy starts at committed history. The source keeps its separate index and working edits.
            copy.run(&["read-tree", &head]).map_err(String::from)?;
            if copy
                .read_tree(&head)
                .map_err(String::from)?
                .iter()
                .ne(files.iter().filter(|(p, _)| !is_local(p)))
            {
                let entry = own_entry(session.project.rev, "Keep in-memory edits");
                super::transaction::record_folder(
                    &copy,
                    &files,
                    Some(&head),
                    &entry,
                    self.opts.timestamp.unwrap_or_else(unix_now),
                )
                .map_err(String::from)?;
            }
        }
        Ok(())
    }

    fn persist(
        &mut self,
        session: &Session,
        states: SoundUpdate,
        checkpoint: Option<(String, Author)>,
    ) -> Result<(), String> {
        if !self.writable() {
            return self
                .outcome()
                .and(Err("The project is waiting for recovery".into()));
        }
        let force = !matches!(states, SoundUpdate::BeforeLoad(_));
        if force {
            self.retry_writes()?;
        }
        let rev = session.project.rev;
        self.last_rev = rev;
        states.apply(&session.project, &mut self.known);
        let stored = self.committed_states.seeds();
        let committed = pick_states(&stored, &self.known.states, force);
        if committed != stored {
            self.committed_states.replace_stored(committed);
            if !force && let Some(id) = self.live_step {
                // A passive observation belongs to this step. The worker's snapshot
                // contains only sounds already eligible for writing at this boundary.
                let snapshot = crate::conductor::history::Snapshot {
                    project: session.project.clone(),
                    sounds: self.committed_states.clone(),
                };
                self.pending_steps
                    .push_back(QueuedWrite::Learned(id, Box::new(snapshot)));
            }
        }
        self.states_given = true;
        self.last_session = Some(session.clone());
        if !force {
            self.retry_writes()?;
        }
        super::media::save_recordings(&self.git.dir, &session.project)?;
        let content = Content::of(
            &session.project,
            &session.perf,
            self.committed_states.seeds(),
        );
        let mut next = super::folder::files(&content)?;
        super::baseline::retain_at_cursor(&self.prev_files, &mut next)?;
        if self.prev_files != next || (self.history_enabled && self.head_oid.is_none()) {
            let mut entry = own_entry(rev, "Keep plugin sounds");
            if let Some((name, author)) = &checkpoint {
                entry.label = name.clone();
                entry.author = author.clone();
            }
            self.commit(session, &entry);
        }
        self.outcome()?;
        if let Some((name, _)) = checkpoint {
            let oid = self
                .head_oid
                .as_deref()
                .filter(|_| self.history_enabled)
                .ok_or(super::CHECKPOINT_NEEDS_GIT)?;
            if let Err(fail) = self.git.checkpoint(&name, oid) {
                if let Fail::Unavailable(why) = fail {
                    self.history_off(why);
                    return Err(super::CHECKPOINT_NEEDS_GIT.into());
                }
                return Err(fail.into());
            }
            if let Some(id) = self.catalog.cursor {
                self.catalog.checkpoint(name, id);
            }
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .checkpoints = self.git.checkpoints()?;
        }
        Ok(())
    }

    fn commit_session(&mut self, session: &Session, entry: &LogEntry) -> Result<(), Fail> {
        self.retry_pending()?;
        super::media::save_recordings(&self.git.dir, &session.project)?;
        let content = Content::of(
            &session.project,
            &session.perf,
            self.committed_states.seeds(),
        );
        let mut next = super::folder::files(&content)?;
        super::baseline::retain_at_cursor(&self.prev_files, &mut next)?;
        let timestamp = self.opts.timestamp.unwrap_or_else(unix_now);
        let write = if let Some(id) = self.live_step.filter(|_| !self.history_enabled) {
            super::transaction::write_offline(
                &self.git,
                &self.prev_files,
                &next,
                entry,
                timestamp,
                id,
            )
            .map(|_| None)
        } else if self.history_enabled
            && self.head_oid.is_some()
            && self.catalog.cursor.is_some()
            && self
                .prev_files
                .iter()
                .filter(|(p, _)| !is_local(p))
                .eq(next.iter().filter(|(p, _)| !is_local(p)))
        {
            super::transaction::write_step(
                &self.git,
                &self.prev_files,
                &next,
                self.head_oid.as_deref(),
                entry,
                timestamp,
                super::transaction::StepWrite::Local,
            )
        } else {
            super::transaction::write(
                &self.git,
                self.history_enabled,
                &self.prev_files,
                &next,
                self.head_oid.as_deref(),
                entry,
                timestamp,
            )
        };
        // A published write set is already our next durable snapshot, even if Git must retry.
        if write.is_ok() || super::transaction::has_pending(&self.git.dir)? {
            self.prev_files = next;
        }
        let previous_head = self.head_oid.clone();
        match write {
            Ok(head) => self.head_oid = head,
            // Git first runs after the complete write set has been published.
            Err(Fail::Unavailable(why)) if self.history_enabled => {
                self.history_off(why);
                self.retry_pending()?;
            }
            Err(fail) => return Err(fail),
        }
        if self.history_enabled && self.head_oid != previous_head {
            self.gc_due = true;
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .committed += 1;
        }
        Ok(())
    }

    fn history_off(&mut self, why: String) {
        self.history_enabled = false;
        self.head_oid = None;
        self.retry_at = Instant::now() + STATE_POLL;
        let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
        status.history_enabled = false;
        status.git_version = None;
        status.head_oid = None;
        status.history_off_reason = Some(why);
    }

    fn check_history(&mut self) {
        if self.history_enabled
            || matches!(self.resume, Resume::OnOpen)
            || !self.recovered
            || self.read_only
            || Instant::now() < self.retry_at
        {
            return;
        }
        self.retry_at = Instant::now() + STATE_POLL;
        let Ok(version) = probe(&self.git.bin, self.git.timeout, &|| {
            self.git.cancelled.load(Ordering::Acquire)
        }) else {
            return;
        };
        if !git_supported(version) {
            return;
        }
        // All retries must validate the cursor from before the first failed read.
        // A later live step can be several edits (or an Undo) away from that base.
        let base = match self.resume {
            Resume::Blocked { base } => base,
            _ => self.live_step,
        };
        match recover(&self.git, true) {
            Ok((snapshot, files)) => {
                let head = snapshot.and_then(|s| s.head_oid);
                let checkpoints = if head.is_some() {
                    match self.git.checkpoints() {
                        Ok(names) => names,
                        Err(fail) => {
                            self.resume = Resume::Blocked { base };
                            self.record_outcome(Err(fail));
                            return;
                        }
                    }
                } else {
                    Vec::new()
                };
                if self.check_live_model(&files).is_err() {
                    return;
                }
                if let Err(fail) = self.load_catalog(head.as_deref()) {
                    self.resume = Resume::Blocked { base };
                    self.record_outcome(Err(fail));
                    return;
                }
                self.head_oid = head;
                if base.is_some() && base != self.catalog.cursor {
                    self.suspend_history_until_open();
                    return;
                }
                self.history_enabled = true;
                self.resume = Resume::Automatic;
                let replay = self.drain_steps();
                self.record_outcome(replay.clone());
                if !self.history_enabled {
                    return;
                }
                let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
                status.history_enabled = true;
                status.history_off_reason = None;
                status.git_version = Some(version);
                status.checkpoints = checkpoints;
                drop(status);
                if replay.is_err() {
                    return;
                }
                let missed = std::mem::take(&mut self.missed);
                if !missed.is_empty() {
                    self.commit_landed(missed);
                }
            }
            Err(Halt::Foreign(why)) => {
                self.read_only = true;
                self.record_outcome(Err(Fail::Error(why)));
            }
            Err(Halt::Failed(fail)) => {
                self.resume = Resume::Blocked { base };
                self.record_outcome(Err(fail));
            }
        }
    }

    fn suspend_history_until_open(&mut self) {
        self.history_off("Reopen the project to use its restored history. Edits continue to be saved in the project folder.".into());
        self.resume = Resume::OnOpen;
        self.status
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .reopen_required = true;
    }

    fn check_live_model(&mut self, files: &Files) -> Result<(), Fail> {
        if files == &self.prev_files {
            return Ok(());
        }
        let why = "Edits are not saved since the folder changed outside Kapellmeister. Use Duplicate as to keep your edits, or reopen this project to load the folder.";
        self.read_only = true;
        self.status
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .reopen_required = true;
        let failure = Fail::Error(why.into());
        self.record_outcome(Err(failure.clone()));
        Err(failure)
    }

    fn retry_writes(&mut self) -> Result<(), Fail> {
        if !self.pending_steps.is_empty() {
            let result = self.drain_steps();
            // The drained queue can already be the requested snapshot. A boundary
            // must acknowledge this retry even when it needs no further file write.
            self.record_outcome(result.clone());
            result?;
        }
        self.retry_pending()
    }

    fn retry_pending(&mut self) -> Result<(), Fail> {
        if super::transaction::has_pending(&self.git.dir)? {
            let (recovered, files) = match recover(&self.git, self.history_enabled) {
                Ok(snapshot) => snapshot,
                Err(Halt::Failed(Fail::Unavailable(why))) if self.history_enabled => {
                    self.history_off(why);
                    recover(&self.git, false).map_err(String::from)?
                }
                Err(why) => return Err(String::from(why).into()),
            };
            self.check_live_model(&files)?;
            let head = recovered.and_then(|r| r.head_oid);
            self.load_catalog(head.as_deref())?;
            self.head_oid = head;
            self.record_outcome(Ok(()));
        }
        Ok(())
    }
}

/// A change the journal makes itself (plugin sounds, a checkpoint).
fn own_entry(rev: u64, label: &str) -> LogEntry {
    LogEntry {
        rev,
        author: Author::User,
        label: label.into(),
        lines: vec![label.into()],
    }
}

/// Non-`local/` file changes between `prev` and `next`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FileDiff {
    pub writes: Vec<(String, Vec<u8>)>,
    pub removals: Vec<String>,
}

/// Compute non-`local/` writes and removals needed to move `prev` to `next`.
pub fn diff_non_local(prev: &Files, next: &Files) -> FileDiff {
    let mut writes = Vec::new();
    let mut removals = Vec::new();
    for (path, bytes) in next {
        if !is_local(path) && prev.get(path) != Some(bytes) {
            writes.push((path.clone(), bytes.clone()));
        }
    }
    for path in prev.keys() {
        if !is_local(path) && !next.contains_key(path) {
            removals.push(path.clone());
        }
    }
    FileDiff { writes, removals }
}

/// Synthetic git author name and email for `author`.
pub fn author_identity(author: &Author) -> (String, String) {
    match author {
        Author::User => ("You".into(), "you@kapellmeister.invalid".into()),
        Author::Agent(name) => {
            let local_part: String = name
                .chars()
                .filter_map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        Some(c.to_ascii_lowercase())
                    } else if c.is_whitespace() {
                        Some('-')
                    } else {
                        None
                    }
                })
                .collect();
            let slug = if local_part.is_empty() {
                "agent".to_string()
            } else {
                local_part
            };
            (name.clone(), format!("{slug}@agents.kapellmeister.invalid"))
        }
        Author::Api => ("API".into(), "api@kapellmeister.invalid".into()),
        Author::Mcp => ("MCP".into(), "mcp@kapellmeister.invalid".into()),
        Author::Osc => ("OSC".into(), "osc@kapellmeister.invalid".into()),
    }
}

/// Format a commit message carrying the change's `label`, `lines` and `rev`.
pub fn commit_message(label: &str, lines: &[String], rev: u64) -> String {
    let mut out = String::from(label.trim());
    if !lines.is_empty() {
        out.push_str("\n\n");
        out.push_str(&lines.join("\n"));
    }
    out.push_str(&format!("\n\nRevision: {rev}\n"));
    out
}

/// Extract `(label, lines, rev)` from a message formatted by [`commit_message`].
pub fn parse_commit_message(msg: &str) -> Option<(String, Vec<String>, u64)> {
    let full = msg.trim_end();
    let trimmed = full
        .rsplit_once("\nStep: ")
        .filter(|(_, id)| id.parse::<u64>().is_ok())
        .map_or(full, |(body, _)| body);
    let (head_and_body, rev_line) = trimmed.rsplit_once("\n\nRevision: ")?;
    let rev: u64 = rev_line.trim().parse().ok()?;
    let (label, lines) = match head_and_body.split_once("\n\n") {
        Some((label, body)) => (label.to_owned(), body.lines().map(str::to_owned).collect()),
        None => (head_and_body.to_owned(), Vec::new()),
    };
    Some((label, lines, rev))
}

/// Several landed edits as one commit's entry: every label with its
/// revision and author, the last revision, and the author if they share one.
pub fn fold_entries(entries: &[LogEntry]) -> LogEntry {
    let first = entries.first().map_or(0, |e| e.rev);
    let last = entries.last().map_or(0, |e| e.rev);
    let shared = entries
        .first()
        .map(|e| e.author.clone())
        .filter(|a| entries.iter().all(|e| e.author == *a));
    LogEntry {
        rev: last,
        author: shared.unwrap_or(Author::User),
        label: format!("{} changes, revisions {first} to {last}", entries.len()),
        lines: entries
            .iter()
            .map(|e| {
                let who = author_identity(&e.author).0;
                format!("{}: {} ({who})", e.rev, e.label)
            })
            .collect(),
    }
}

/// Whether background packing may run now: only while stopped and once
/// `loose` objects reach `threshold`.
pub fn should_gc(playing: bool, loose: u64, threshold: u64) -> bool {
    !playing && threshold > 0 && loose >= threshold
}

/// Whether a plugin state of `bytes_len` may be committed with any change.
pub fn keep_state(bytes_len: usize, force: bool) -> bool {
    force || bytes_len <= LARGE_STATE_BYTES
}

/// The states to commit: each `known` one, but one over 1 MiB only when
/// `all` (a checkpoint); until then the `committed` bytes of its slot stay.
pub fn pick_states(committed: &[Seed], known: &[Seed], all: bool) -> Vec<Seed> {
    known
        .iter()
        .filter_map(|seed| {
            if keep_state(seed.2.len(), all) {
                return Some(seed.clone());
            }
            committed
                .iter()
                .find(|(slot, plugin, _)| *slot == seed.0 && *plugin == seed.1)
                .cloned()
        })
        .collect()
}
