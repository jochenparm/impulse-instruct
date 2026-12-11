//! Named project folders. Edits are written in the background. Operations
//! that acknowledge a checkpoint or replace the open project wait for its
//! durable boundary off the conductor and audio threads.

pub mod file;
pub mod folder;
pub mod git;
pub mod journal;
mod lifecycle;
pub mod recovery;
mod transaction;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::command::Author;
use crate::conductor;
use crate::engine::supervisor::Seed;
use file::{Content, decode, encode, valid_name};
use lifecycle::{Directory, OpenFolder};

pub use crate::conductor::{RECORDING, TAKE_PENDING};

/// Read the state of the plugins at this revision from a non-audio thread.
pub type States = Arc<dyn Fn(u64, bool) -> Result<Vec<Seed>, String> + Send + Sync>;
pub type Changes = Arc<dyn Fn() -> u64 + Send + Sync>;

pub const CHECKPOINT_NEEDS_GIT: &str =
    "The project is saved. A named checkpoint needs git 2.36 or newer.";

/// Current project and the durable history available to its callers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub name: String,
    pub busy: bool,
    pub history_enabled: bool,
    pub history_off_reason: Option<String>,
    pub checkpoints: Vec<String>,
    pub error: Option<String>,
}

/// A folder or an unconverted single-file project. An unreadable project
/// stays listed with the reason it cannot be opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub name: String,
    pub modified: u64,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct Handle(Arc<Inner>, Option<u64>);

struct Inner {
    conductor: conductor::Handle,
    directory: Directory,
    active: RwLock<OpenFolder>,
    states: OnceLock<States>,
    operations: Mutex<()>,
    busy: AtomicBool,
}

struct Operation<'a> {
    _guard: MutexGuard<'a, ()>,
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
        let directory = Directory::new(home)?;
        let first = directory.startup()?;
        let handle = Self(
            Arc::new(Inner {
                conductor,
                directory,
                active: RwLock::new(first.clone()),
                states: OnceLock::new(),
                operations: Mutex::new(()),
                busy: AtomicBool::new(false),
            }),
            None,
        );
        handle.install(&first, Author::User, None)?;
        Ok(handle)
    }

    pub fn in_epoch(&self, epoch: u64) -> Handle {
        Handle(self.0.clone(), Some(epoch))
    }

    pub fn engine(&self, states: States) {
        let _ = self.0.states.set(states);
    }

    pub fn before_plugin_load(&self, session: &crate::command::Session, states: Vec<Seed>) {
        if let Ok(Err(reason)) = self
            .0
            .conductor
            .persist_journal(session.project.rev, states, None)
            .recv_timeout(Duration::from_secs(3))
        {
            log::warn!("project before plugin load: {reason}");
        }
    }

    pub fn status(&self) -> Status {
        let folder = self.active();
        let state = folder.journal.status();
        Status {
            name: folder.name,
            busy: self.0.busy.load(Ordering::Acquire),
            history_enabled: state.history_enabled,
            history_off_reason: state.history_off_reason,
            checkpoints: state.checkpoints,
            error: state.stalled.or(state.last_error),
        }
    }

    pub fn list(&self) -> Result<Vec<Listed>, String> {
        self.0.directory.list()
    }

    /// Name the revision whose complete state reaches disk.
    pub fn checkpoint(&self, name: &str, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        self.persist(&self.active().journal, Some((name, author)))
    }

    pub fn open(&self, name: &str, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        if self.active().name == name {
            return Ok(self.0.conductor.view().session.project.rev);
        }
        self.switch(author, || self.0.directory.open(name))
    }

    pub fn new_project(&self, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        self.switch(author, || {
            self.0
                .directory
                .create("Untitled", Content::default(), "New project")
        })
    }

    /// Duplicate the current folder and its history, then open the copy.
    pub fn duplicate(&self, name: &str, author: Author) -> Result<u64, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        self.wait_for_take()?;
        let current = self.active();
        let rev = self.persist(&current.journal, None)?;
        let next = self.0.directory.duplicate(&current, name)?;
        self.install(&next, author, Some(rev))
    }

    pub fn rename(&self, name: &str) -> Result<String, String> {
        let _op = self.operation()?;
        valid_name(name)?;
        let mut current = self.active();
        if current.name != name {
            self.0.directory.rename(&mut current, name)?;
            *self.0.active.write().unwrap_or_else(|e| e.into_inner()) = current;
            self.0.directory.remember(name)?;
        }
        Ok(name.to_owned())
    }

    /// Paths are accepted only by the window's explicit export and import operations.
    pub fn export(&self, path: &Path, replace: bool) -> Result<(), String> {
        let _op = self.operation()?;
        let (_, content) = self.capture()?;
        let bytes = encode(&content, None, false)?;
        crate::paths::write_file(path, &bytes, replace)
            .map_err(|why| format!("{} was not written: {why}", path.display()))
    }

    pub fn import(&self, path: &Path) -> Result<u64, String> {
        let _op = self.operation()?;
        let bytes = std::fs::read(path).map_err(|why| format!("{}: {why}", path.display()))?;
        let content = decode(&bytes)?.content;
        let name = path
            .file_stem()
            .and_then(|n| n.to_str())
            .filter(|n| valid_name(n).is_ok())
            .unwrap_or("Imported");
        self.switch(Author::User, || {
            self.0
                .directory
                .create(name, content, &format!("Import {name}"))
        })
    }

    pub fn close(&self, timeout: Duration) -> Result<(), String> {
        let _op = self.operation()?;
        let current = self.active();
        self.persist(&current.journal, None)?;
        current.journal.close(None, timeout);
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
        if self
            .1
            .is_some_and(|epoch| self.0.conductor.view().epoch() != epoch)
        {
            return Err(conductor::REPLACED.into());
        }
        self.0.busy.store(true, Ordering::Release);
        Ok(Operation {
            _guard: guard,
            busy: &self.0.busy,
        })
    }

    fn wait_for_take(&self) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let view = self.0.conductor.view();
            if view.session.perf.playing && view.session.perf.record.is_some() {
                return Err(RECORDING.into());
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
        self.wait_for_take()?;
        let next = prepare()?;
        let rev = self.persist(&self.active().journal, None)?;
        self.install(&next, author, Some(rev))
    }
}
