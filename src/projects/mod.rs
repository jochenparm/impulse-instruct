//! Named project folders. Edits are written in the background. Operations
//! that acknowledge a checkpoint or replace the open project wait for its
//! durable boundary off the conductor and audio threads.

mod baseline;
pub mod file;
pub mod folder;
pub mod git;
mod git_lock;
pub(crate) mod history;
pub mod journal;
mod lifecycle;
pub mod media;
pub mod recovery;
mod render;
pub(crate) mod sound;
mod transaction;
mod working_file;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::command::Author;
use crate::conductor;
use crate::engine::supervisor::{CaptureAt, Supervisor};
use file::{Content, decode, valid_name};
use lifecycle::{Directory, OpenFolder};

pub use crate::conductor::{RECORDING, TAKE_PENDING};

pub const CHECKPOINT_NEEDS_GIT: &str =
    "The project is saved. A named checkpoint needs git 2.36 or newer.";

/// Current project and the durable history available to its callers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub name: String,
    pub busy: bool,
    pub history_enabled: bool,
    pub history_pending: bool,
    pub history_off_reason: Option<String>,
    pub checkpoints: Vec<String>,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl Status {
    pub(crate) fn checkpoint_refusal(&self) -> Option<String> {
        if self.error.as_deref() == Some(journal::WRITER_STOPPED) {
            return self.error.clone();
        }
        if self.history_pending {
            return Some("Waiting for the first project commit.".into());
        }
        (!self.history_enabled).then(|| match &self.history_off_reason {
            Some(why) if why != CHECKPOINT_NEEDS_GIT => format!("{why}\n{CHECKPOINT_NEEDS_GIT}"),
            _ => CHECKPOINT_NEEDS_GIT.to_owned(),
        })
    }
}

/// A folder or an unconverted single-file project. An unreadable project
/// stays listed with the reason it cannot be opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub name: String,
    pub modified: u64,
    pub error: Option<String>,
}

/// The arguments of every request that names a project or a checkpoint, over
/// HTTP, MCP and from the Producer: the name exactly as given, nothing else.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Named {
    pub name: String,
}

impl Named {
    /// The name in `args`, or why they are not just a name.
    pub fn parse(args: &serde_json::Map<String, serde_json::Value>) -> Result<String, String> {
        serde_json::from_value::<Self>(args.clone().into())
            .map(|named| named.name)
            .map_err(|e| e.to_string())
    }
}

#[derive(Clone)]
pub struct Handle(Arc<Inner>, Option<u64>);

struct Inner {
    sample_rate: u32,
    conductor: conductor::Handle,
    directory: Directory,
    active: RwLock<OpenFolder>,
    renderer: OnceLock<crate::engine::bounce::Studio>,
    rendering: Mutex<()>,
    capture: OnceLock<sound::Capture>,
    capture_warning: RwLock<Option<String>>,
    operations: Mutex<Option<std::fs::File>>,
    busy: AtomicBool,
}

struct Operation<'a> {
    owner: MutexGuard<'a, Option<std::fs::File>>,
    busy: &'a AtomicBool,
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

impl Handle {
    /// Recover the last project or create the first one before starting the engine.
    pub fn start(conductor: conductor::Handle, home: PathBuf) -> Result<Self, String> {
        Self::start_at(conductor, home, 48_000)
    }

    pub fn start_at(
        conductor: conductor::Handle,
        home: PathBuf,
        sample_rate: u32,
    ) -> Result<Self, String> {
        let mut directory = Directory::new(home)?;
        let owner = directory.claim()?;
        let first = directory.startup()?;
        let handle = Self(
            Arc::new(Inner {
                sample_rate,
                conductor,
                directory,
                active: RwLock::new(first.clone()),
                renderer: OnceLock::new(),
                rendering: Mutex::new(()),
                capture: OnceLock::new(),
                capture_warning: RwLock::default(),
                operations: Mutex::new(Some(owner)),
                busy: AtomicBool::new(false),
            }),
            None,
        );
        handle.install(&first, Author::User, None)?;
        handle.listen_for_cursor_moves()?;
        Ok(handle)
    }

    pub fn in_epoch(&self, epoch: u64) -> Handle {
        Handle(self.0.clone(), Some(epoch))
    }

    pub fn attach_engine(&self, supervisor: &Supervisor) {
        let capture = Arc::new(supervisor.clone());
        let editors = Arc::downgrade(&capture);
        if self.bind_capture(
            supervisor.engine_instance(),
            Arc::new(move |epoch, rev, at, timeout| {
                capture
                    .capture_boundary(epoch, rev, at)?
                    .recv_timeout(timeout)
                    .map_err(|e| format!("Plugin capture did not finish: {e}"))?
            }),
        ) {
            // The supervisor holds a conductor handle until its last owner leaves.
            self.0
                .conductor
                .after_cursor(Box::new(move |epoch, cursor, done| {
                    if let Some(supervisor) = editors.upgrade() {
                        supervisor.after_cursor(epoch, cursor, done);
                    } else {
                        done(Err("the engine has stopped".into()));
                    }
                }));
        }
        let conductor = self.0.conductor.clone();
        supervisor.on_sound_change(Arc::new(move |event, cursor| {
            if let Some(cursor) = cursor {
                conductor
                    .loaded_sound(event, cursor)
                    .recv()
                    .map_err(|_| "The conductor stopped while loading the sound.")?
            } else {
                conductor.settled_sound(event);
                Ok(())
            }
        }));
        let conductor = self.0.conductor.clone();
        let instance = supervisor.engine_instance();
        supervisor.before_load_with_sequence(move |session, states, sequence| {
            let stamp = (instance, sequence);
            if let Err(why) = conductor
                .persist_sounds(
                    session.project.rev,
                    Some(stamp),
                    sound::SoundUpdate::BeforeLoad(states),
                    None,
                )
                .recv_timeout(Duration::from_secs(3))
                .map_err(|e| e.to_string())
                .and_then(|r| r)
            {
                log::warn!("project before plugin load: {why}");
            }
        });
    }

    pub(crate) fn bind_capture(&self, engine: u64, capture: sound::Capture) -> bool {
        if self.0.capture.set(capture).is_ok() {
            self.0.conductor.sound_engine(engine);
            return true;
        }
        false
    }

    pub fn status(&self) -> Status {
        let folder = self.0.active.read().unwrap_or_else(|e| e.into_inner());
        let state = folder.journal.status();
        Status {
            name: folder.name.clone(),
            busy: self.0.busy.load(Ordering::Acquire),
            history_enabled: state.history_enabled,
            history_pending: state.history_pending,
            history_off_reason: state.history_off_reason,
            checkpoints: state.checkpoints,
            error: folder
                .journal
                .check_running()
                .err()
                .or(state.stalled)
                .or(state.last_error),
            warning: self
                .0
                .capture_warning
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .or_else(|| folder.startup_notice.clone()),
        }
    }

    pub fn list(&self) -> Result<Vec<Listed>, String> {
        self.0.directory.list()
    }

    /// Name the revision whose complete state reaches disk.
    pub fn checkpoint(&self, name: &str, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        Ok(self
            .persist(CaptureAt::Checkpoint, Some((name, author)), lifecycle::WAIT)?
            .0)
    }

    pub fn open(&self, name: &str, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        let current = self.active();
        if current.name == name {
            if !current.journal.status().reopen_required {
                return Ok(self.0.conductor.view().session.project.rev);
            }
            self.wait_for_take(&author)?;
            let (view, _source) = self.capture(CaptureAt::Switch, lifecycle::WAIT)?;
            let rev = view.session.project.rev;
            let mut next = current;
            next.initial = next.journal.read_for_reopen()?;
            next.label = format!("Open “{name}”");
            next.startup_notice = None;
            return self.install(&next, author, Some(rev));
        }
        self.switch(author, || self.0.directory.open(name))
    }

    pub fn new_project(&self, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        self.switch(author, || {
            self.0.directory.create(
                "Untitled",
                Content::default(),
                Default::default(),
                "New project",
            )
        })
    }

    /// Duplicate the current folder and its history, then open the copy.
    pub fn duplicate(&self, name: &str, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        self.wait_for_take(&author)?;
        let (view, mut source) = self.capture(CaptureAt::Switch, lifecycle::WAIT)?;
        let rev = view.session.project.rev;
        let stamp = source.as_ref().map(|s| (s.engine_instance, s.sequence));
        let update = source
            .as_mut()
            .map_or(sound::SoundUpdate::Stored, sound::SoundUpdate::captured);
        let mut accepted_rev = rev;
        let next = self.0.directory.duplicate(name, |stage| {
            let (written, receipt) =
                self.0
                    .conductor
                    .duplicate_project(rev, stamp, update, stage.to_owned());
            written
                .recv()
                .map_err(|_| journal::WRITER_STOPPED.to_owned())??;
            accepted_rev = receipt.recv().map_err(|e| e.to_string())?.0;
            Ok(())
        })?;
        self.install(&next, author, Some(accepted_rev))
    }

    pub fn rename(&self, name: &str) -> Result<String, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        let mut current = self.active();
        if current.name != name {
            let result = self.0.directory.rename(&mut current, name);
            *self.0.active.write().unwrap_or_else(|e| e.into_inner()) = current;
            result?;
        }
        Ok(name.to_owned())
    }

    /// Paths are accepted only by the window's explicit export and import operations.
    pub fn export(&self, path: &Path, replace: bool) -> Result<(), String> {
        let _op = self.operation()?;
        let (view, mut snapshot) = self.capture(CaptureAt::Checkpoint, lifecycle::WAIT)?;
        let mut states = if snapshot.as_ref().is_none_or(|s| !s.unavailable.is_empty()) {
            self.active().journal.states_at(view.session.project.rev)?
        } else {
            sound::StoredSounds::default()
        };
        if let Some(snapshot) = snapshot.as_mut() {
            sound::SoundUpdate::captured(snapshot).apply(&view.session.project, &mut states);
        }
        let content = Content::of(&view.session.project, &view.session.perf, states.states);
        let bytes = file::portable(&content, &self.active().journal.status().dir)?;
        crate::paths::write_file(path, &bytes, replace)
            .map_err(|why| format!("{} was not written: {why}", path.display()))
    }

    pub fn import(&self, path: &Path) -> Result<u64, String> {
        let _op = self.operation()?;
        let bytes = std::fs::read(path).map_err(|why| format!("{}: {why}", path.display()))?;
        let imported = decode(&bytes)?;
        let name = path
            .file_stem()
            .and_then(|n| n.to_str())
            .filter(|n| valid_name(n).is_ok())
            .unwrap_or("Imported");
        self.switch(Author::User, || {
            self.0.directory.create(
                name,
                imported.content,
                imported.media,
                &format!("Import {name}"),
            )
        })
    }

    pub fn close(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let guard = loop {
            match self.0.operations.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) if remaining().is_zero() => {
                    return Err("A project operation is still in progress".into());
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(remaining().min(Duration::from_millis(5)));
                }
            }
        };
        let mut op = self.check_owner(guard)?;
        let capture = self
            .0
            .conductor
            .set_closing(true)
            .recv_timeout(remaining())
            .map_err(|why| why.to_string())
            .and_then(|()| self.persist(CaptureAt::Close, None, remaining()));
        let (_rev, _source) = capture.inspect_err(|_| {
            self.0.conductor.set_closing(false);
        })?;
        self.active().journal.finish(None, remaining())?;
        // A forked child can still hold this file description until exec.
        // Release ownership after the writer stops, even while that copy exists.
        op.owner
            .as_ref()
            .expect("an active operation holds the project selection")
            .unlock()
            .map_err(|why| format!("Could not release the project selection: {why}"))?;
        op.owner.take();
        Ok(())
    }

    fn active(&self) -> OpenFolder {
        self.0
            .active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn operation(&self) -> Result<Operation<'_>, String> {
        let guard = self.0.operations.lock().unwrap_or_else(|e| e.into_inner());
        self.check_owner(guard)
    }

    fn check_owner<'a>(
        &'a self,
        guard: MutexGuard<'a, Option<std::fs::File>>,
    ) -> Result<Operation<'a>, String> {
        if guard.is_none() {
            return Err("The project is closed".into());
        }
        if self
            .1
            .is_some_and(|epoch| self.0.conductor.view().epoch() != epoch)
        {
            return Err(conductor::REPLACED.into());
        }
        self.0.busy.store(true, Ordering::Release);
        Ok(Operation {
            owner: guard,
            busy: &self.0.busy,
        })
    }

    fn wait_for_take(&self, author: &Author) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let view = self.0.conductor.view();
            if let Some(why) = conductor::recording_conflict(&view.session, author) {
                return Err(why.into());
            }
            if !self
                .0
                .conductor
                .shared()
                .take_pending
                .load(Ordering::Acquire)
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(TAKE_PENDING.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn switch(
        &self,
        author: Author,
        prepare: impl FnOnce() -> Result<OpenFolder, String>,
    ) -> Result<u64, String> {
        self.wait_for_take(&author)?;
        let (rev, _source) = self.persist(CaptureAt::Switch, None, lifecycle::WAIT)?;
        let next = prepare()?;
        self.install(&next, author, Some(rev))
    }
}

#[cfg(test)]
#[test]
fn close_reopens_the_saved_project_while_both_lock_descriptors_are_inherited() {
    use std::os::fd::BorrowedFd;

    let home = recovery::staging_dir(&std::env::temp_dir()).unwrap();
    let start = || {
        let conductor = conductor::spawn(Default::default(), Box::new(|_| true)).0;
        Handle::start(conductor, home.clone())
    };
    let projects = start().unwrap();
    let wait = Duration::from_secs(8);
    let name = projects.status().name;
    projects
        .0
        .conductor
        .submit(crate::command::Transaction {
            label: "Tempo".into(),
            author: Author::User,
            at: crate::command::At::Now,
            cmds: vec![crate::command::Command::SetTempo { bpm: 149.0 }],
        })
        .recv_timeout(wait)
        .unwrap()
        .unwrap();

    // dup retains the same open file descriptions as fork, without inheriting
    // pipes or locks belonging to other tests running in this process.
    let selection = projects
        .0
        .operations
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .try_clone()
        .unwrap();
    let lock_path = projects
        .active()
        .journal
        .status()
        .dir
        .join("local/journal.lock");
    let fd = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .find(|entry| std::fs::read_link(entry.path()).is_ok_and(|path| path == lock_path))
        .expect("the running writer holds the folder lock")
        .file_name();
    // SAFETY: this project's writer owns the descriptor until we call close below.
    let folder = unsafe { BorrowedFd::borrow_raw(fd.to_str().unwrap().parse().unwrap()) }
        .try_clone_to_owned()
        .unwrap();
    let reason = start()
        .err()
        .expect("a running instance owns the selection");
    assert!(reason.contains("used by another instance"), "{reason}");
    projects.close(wait).unwrap();
    let reopened = start().unwrap();
    let status = reopened.status();
    let bpm = reopened.0.conductor.view().session.project.tempo.bpm;
    drop((selection, folder));
    reopened.close(wait).unwrap();
    std::fs::remove_dir_all(home).unwrap();
    assert_eq!(status.name, name);
    assert_eq!(status.error, None);
    assert_eq!(bpm, 149.0);
}

#[cfg(test)]
#[test]
fn a_new_folder_survives_exit_before_its_first_commit_even_without_git() {
    let home = recovery::staging_dir(&std::env::temp_dir()).unwrap();
    let stage = recovery::staging_dir(&home).unwrap();
    let mut initial = Content::default();
    initial.project.tempo.bpm = 137.0;
    let writer = journal::Journal::stage(stage, &initial, "Recovered autosave").unwrap();
    let folder = home.join("Recovered");
    writer.rename_to(&folder).unwrap();
    assert!(writer.status().history_pending);
    assert!(recovery::try_lock_folder(&folder).is_err());
    writer.finish(None, lifecycle::WAIT).unwrap();
    assert!(!folder.join(".git").exists());
    let recovered = recovery::reopen_repo_with(&folder, &home.join("missing-git"))
        .unwrap()
        .unwrap();
    assert_eq!(recovered.content.project.tempo.bpm, 137.0);
    assert_eq!(recovered.label, "Recovered autosave");
    assert!(!transaction::has_pending(&folder).unwrap());
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(test)]
#[test]
fn a_stopped_project_writer_reports_the_same_reason_at_checkpoint() {
    let home = recovery::staging_dir(&std::env::temp_dir()).unwrap();
    let conductor = conductor::spawn(crate::command::Session::default(), Box::new(|_| true)).0;
    let projects = Handle::start(conductor.clone(), home.clone()).unwrap();
    projects
        .active()
        .journal
        .finish(None, lifecycle::WAIT)
        .unwrap();
    let tx = crate::command::Transaction {
        label: "After writer stopped".into(),
        author: Author::User,
        at: crate::command::At::Now,
        cmds: vec![crate::command::Command::SetTempo { bpm: 149.0 }],
    };
    conductor
        .submit(tx)
        .recv_timeout(lifecycle::WAIT)
        .unwrap()
        .unwrap();
    let status = projects
        .status()
        .error
        .expect("stopped writer must be visible");
    assert!(status.contains("no longer saved"), "{status}");
    let mut offline = projects.status();
    offline.history_enabled = false;
    offline.history_off_reason = Some(CHECKPOINT_NEEDS_GIT.into());
    assert_eq!(
        offline.checkpoint_refusal().as_deref(),
        Some(status.as_str())
    );
    assert_eq!(
        projects.checkpoint("Lost", Author::User).unwrap_err(),
        status
    );
    assert!(
        conductor
            .undo()
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .is_some()
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(test)]
#[test]
fn an_evicted_step_loads_off_the_conductor_and_cannot_replace_a_new_edit() {
    use crate::command::{At, Author, Command, Session, Transaction};
    use crossbeam_channel::bounded;
    if !std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|r| r.status.success())
    {
        return;
    }
    let home = recovery::staging_dir(&std::env::temp_dir()).unwrap();
    let conductor = conductor::spawn(Session::default(), Box::new(|_| true)).0;
    let projects = Handle::start(conductor.clone(), home.clone()).unwrap();
    let wait = Duration::from_secs(30);
    let edit = |bpm| {
        conductor
            .submit(Transaction {
                at: At::Now,
                author: Author::Api,
                label: format!("Tempo {bpm}"),
                cmds: vec![Command::SetTempo { bpm }],
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
    };
    edit(91.0);
    let old = conductor.view().current_step;
    // Give each durable step its own deadline as the warm history fills.
    let journal = projects.active().journal;
    for n in 0..=conductor::UNDO_DEPTH {
        edit(100.0 + (n % 40) as f64);
        journal.flush(wait).unwrap();
    }
    let view = conductor.view();
    assert!(
        !view
            .history_tree
            .iter()
            .find(|step| step.id == old)
            .unwrap()
            .has_snapshot
    );

    let (entered, waiting) = bounded(1);
    let (release, paused) = bounded(1);
    journal
        .sender()
        .send(journal::JournalEvent::LoadStep(
            old,
            Box::new(move |loaded| {
                assert_eq!(loaded.unwrap().project.tempo.bpm, 91.0);
                entered.send(()).unwrap();
                paused
                    .recv_timeout(wait)
                    .expect("conductor remains available during history read");
            }),
        ))
        .unwrap();
    waiting.recv_timeout(wait).unwrap();
    let going = conductor.go_to(old);
    edit(177.0);
    release.send(()).unwrap();
    assert!(going.recv_timeout(wait).unwrap().is_none());
    assert_eq!(conductor.view().session.project.tempo.bpm, 177.0);
    assert!(conductor.go_to(old).recv_timeout(wait).unwrap().is_some());
    assert_eq!(conductor.view().current_step, old);
    assert_eq!(conductor.view().session.project.tempo.bpm, 91.0);
    projects.close(wait).unwrap();
    drop(projects);
    std::fs::remove_dir_all(home).unwrap();
}
