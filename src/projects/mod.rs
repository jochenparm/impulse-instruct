//! Project files: the session saved under a name, opened again, and kept
//! in an autosave between runs.
//!
//! Projects live in `<data folder>/projects/<name>.kmproj` and are named,
//! never addressed by a path: that is all the Producer, the HTTP API and
//! MCP get.  Only the window's export and import take a path.
//!
//! [`Handle`] does all of it, one operation at a time.  Its calls read and
//! write files and ask the plugins for their states, so they block: call
//! them off the UI thread.  [`Handle::status`] is the exception.

pub mod file;
pub mod folder;
pub mod git;
pub mod journal;
pub mod recovery;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::Serialize;

use crate::command::{Author, Session};
use crate::conductor::{self, View};
use crate::engine::supervisor::Seed;
use crate::model::Project;
use file::{Content, EXTENSION, Of, decode, encode_of, kept, slots, valid_name};

/// Where the named projects are, inside the data folder.
const PROJECTS: &str = "projects";
/// The session as it last was: reopened at start, also after a crash.
const AUTOSAVE: &str = "autosave.kmproj";
/// The project that was last thrown away unsaved; import it to have it back.
const DISCARDED: &str = "discarded.kmproj";
/// The project an open would throw away, until the open is accepted.
const DISCARDING: &str = "discarded.next.kmproj";
/// An autosave that could not be read, kept so that nothing writes over it.
const UNREADABLE: &str = "autosave.unreadable.kmproj";
/// Held by the one instance the autosave belongs to.
const LOCK: &str = "autosave.lock";
/// Held, in the projects folder, by whichever instance writes a project.
const WRITERS: &str = ".writing.lock";
/// How often the autosave is written while the project changes.
const EVERY: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(1);
/// How often a save asks the plugins again when the project moved on.
const ATTEMPTS: usize = 3;
/// How long an open waits for a take that just ended to land, and how
/// often it looks: the MIDI thread finishes a take within milliseconds.
const LANDING: Duration = Duration::from_secs(1);
const LOOK: Duration = Duration::from_millis(5);

/// Why a project with unsaved changes is not replaced.
pub const UNSAVED: &str = "the project has unsaved changes: save it first";
/// Part of the refusal to save over a file another instance saved since.
pub const SAVED_ELSEWHERE: &str = "was saved elsewhere since it was opened here";
pub use crate::conductor::{RECORDING, TAKE_PENDING};

/// Every plugin's state of the project at a revision: the engine's
/// [`Supervisor::project_states`](crate::engine::supervisor::Supervisor::project_states)
/// when the flag is set, else its `project_states_last_known` (for recovery).
pub type States = Arc<dyn Fn(u64, bool) -> Result<Vec<Seed>, String> + Send + Sync>;
/// How often a plugin's state changed without a command: the engine's
/// [`Supervisor::state_changes`](crate::engine::supervisor::Supervisor::state_changes).
pub type Changes = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Which project is open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `None`: it was never saved under a name.
    pub name: Option<String>,
    /// It differs from what its file holds (or, without a file, from an
    /// empty project), or a plugin's state changed since.
    pub dirty: bool,
    /// A save or an open is under way.
    pub busy: bool,
}

/// A project in the projects folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub name: String,
    /// When its file last changed, in seconds since 1970.
    pub modified: u64,
}

/// How everyone saves and opens projects.
#[derive(Clone)]
pub struct Handle(Arc<Inner>, Option<u64>);

struct Inner {
    conductor: conductor::Handle,
    home: PathBuf,
    engine: OnceLock<(States, Changes)>,
    /// The shadow journal, told of every save as a checkpoint.
    journal: OnceLock<crossbeam_channel::Sender<journal::JournalEvent>>,
    /// One operation at a time: held across files, the plugins and the
    /// conductor on purpose.  None of them calls back into here.
    op: Mutex<()>,
    /// Serializes recovery writes and selection of the project they belong to.
    /// Counts supervisor checkpoints so captures at the same song revision can be ordered.
    recovery: Mutex<u64>,
    busy: AtomicBool,
    state: Mutex<State>,
    /// The autosave is this instance's while it holds the lock file.
    lock: Option<std::fs::File>,
}

#[derive(Default)]
struct State {
    name: Option<String>,
    /// What the project is compared with for unsaved changes: its file's
    /// project, or an empty one for a new project.  `None` when there is
    /// nothing it was saved as (an import, or a recovered session with
    /// unsaved changes): then it counts as unsaved.
    saved: Option<Arc<Project>>,
    /// The engine's count of plugin state changes when it was saved or
    /// opened.
    changes: u64,
    /// A fingerprint of the named file's bytes as this instance last read
    /// or wrote them, so that a save does not write over what another
    /// instance saved there since.
    file: Option<u64>,
    autosaved: Option<Autosaved>,
    /// Whether the project differs from `saved`, as judged at a revision.
    judged: Option<(u64, bool)>,
    /// Write the autosave at the next tick, whatever the clock says.
    due: bool,
}

impl State {
    /// An empty project that was never saved: unchanged while it is empty.
    fn new_project() -> State {
        State {
            saved: Some(Arc::default()),
            ..State::default()
        }
    }
}

/// A fingerprint of a file's bytes.
fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// What the autosave holds, and the revision it was taken at.
struct Autosaved {
    rev: u64,
    /// The count of plugin state changes before its states were captured.
    changes: u64,
    name: Option<String>,
    unsaved: bool,
    baseline: Option<u64>,
    content: Content,
}

/// An operation under way: nothing else starts until it is dropped.
struct Op<'a> {
    _one_at_a_time: MutexGuard<'a, ()>,
    busy: &'a AtomicBool,
}

impl Drop for Op<'_> {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

impl Handle {
    /// The projects of the data folder `home`, for the session `conductor`
    /// owns.  If no other instance has the autosave, the session it holds
    /// is opened and kept up to date from here on.
    pub fn start(conductor: conductor::Handle, home: PathBuf) -> Handle {
        let lock = lock(&home);
        if lock.is_none() {
            log::warn!(
                "projects: {} is used by another Kapellmeister or cannot be written: this one \
                 neither reopens the last project nor autosaves",
                home.display()
            );
        }
        let handle = Handle(
            Arc::new(Inner {
                conductor,
                home,
                engine: OnceLock::new(),
                journal: OnceLock::new(),
                op: Mutex::new(()),
                recovery: Mutex::new(0),
                busy: AtomicBool::new(false),
                state: Mutex::new(State::new_project()),
                lock,
            }),
            None,
        );
        if handle.0.lock.is_some() {
            handle.reopen();
            let inner = Arc::downgrade(&handle.0);
            let spawned = std::thread::Builder::new()
                .name("autosave".into())
                .spawn(move || autosaver(inner));
            if let Err(e) = spawned {
                log::error!("projects: no autosave thread: {e}");
            }
        }
        handle
    }

    /// Bind a delayed operation or a confirmation to the project it was prepared for.
    pub fn in_epoch(&self, epoch: u64) -> Handle {
        Handle(self.0.clone(), Some(epoch))
    }

    /// Where plugin states and the count of their changes come from, once
    /// an engine runs.  Without one a save keeps the states the project was
    /// opened with.
    pub fn engine(&self, states: States, changes: Changes) {
        self.state().changes = changes();
        let _ = self.0.engine.set((states, changes));
    }

    /// Tell the shadow journal of every save (never waited on).
    pub fn journal(&self, tx: crossbeam_channel::Sender<journal::JournalEvent>) {
        let _ = self.0.journal.set(tx);
    }

    /// Whether this instance reopens and writes the autosave.
    pub fn autosaves(&self) -> bool {
        self.0.lock.is_some()
    }

    /// Which project is open and whether it has unsaved changes.  Cheap:
    /// the window asks every frame.
    pub fn status(&self) -> Status {
        let view = self.0.conductor.view();
        Status {
            dirty: self.dirty(&view),
            name: self.state().name.clone(),
            busy: self.0.busy.load(Ordering::Acquire),
        }
    }

    /// The projects there are, the one changed last first.
    pub fn list(&self) -> Result<Vec<Listed>, String> {
        let dir = self.0.home.join(PROJECTS);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{} cannot be read: {e}", dir.display())),
        };
        let mut listed: Vec<Listed> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_stem()?.to_str()?;
                let ours = path.extension()? == EXTENSION && valid_name(name).is_ok();
                let changed = entry.metadata().ok()?.modified().ok()?;
                ours.then(|| Listed {
                    name: name.into(),
                    modified: changed
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs()),
                })
            })
            .collect();
        listed.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
        Ok(listed)
    }

    /// Save the project under the name it has.
    pub fn save(&self) -> Result<String, String> {
        // The name is read under the operation lock: an open that was
        // under way must not make this write one project over another.
        let _op = self.op()?;
        let name = self.state().name.clone();
        let name = name.ok_or("this project has no name yet: save it under one")?;
        self.save_locked(&name, false)
    }

    /// Save the project as `name` from now on.  Another project of that
    /// name is kept unless `replace` says otherwise.
    pub fn save_as(&self, name: &str, replace: bool) -> Result<String, String> {
        let _op = self.op()?;
        valid_name(name)?;
        self.save_locked(name, replace)
    }

    fn save_locked(&self, name: &str, replace: bool) -> Result<String, String> {
        let (own, file) = {
            let state = self.state();
            (state.name.as_deref() == Some(name), state.file)
        };
        let path = self.path(name);
        let changes = self.changes();
        let (rev, content, _recovery) = self.snapshot_for_recovery(true)?;
        // Every instance writes the projects folder one save at a time, so
        // that the check below and the write go together.
        let _writers = self.writers()?;
        // Another instance may have saved this project since it was read
        // here: a save of its own name keeps that unless told to replace.
        if own && !replace {
            let now = std::fs::read(&path).ok().map(|bytes| fingerprint(&bytes));
            if now.is_some() && now != file {
                return Err(format!(
                    "\"{name}\" {SAVED_ELSEWHERE}: save it under another name, or replace it"
                ));
            }
        }
        let written = self
            .write(&path, &content, Of::default(), replace || own)
            .map_err(|e| match e.kind() {
                ErrorKind::AlreadyExists => format!("there is a project named \"{name}\" already"),
                _ => format!("\"{name}\" was not saved: {e}"),
            })?;
        {
            let mut state = self.state();
            state.name = Some(name.into());
            state.saved = Some(Arc::new(content.project.clone()));
            state.file = Some(fingerprint(&written));
            state.changes = changes;
            state.judged = None;
        }
        log::info!("projects: saved \"{name}\"");
        if let Some(journal) = self.0.journal.get() {
            let _ = journal.send(journal::JournalEvent::Checkpoint {
                rev,
                label: format!("Save \"{name}\""),
                states: content.states.clone(),
            });
        }
        // The autosave is what opens at the next start: it must not be
        // older than the file.
        if let Err(why) = self.write_autosave(rev, changes, content) {
            log::warn!("projects: no autosave: {why}");
        }
        Ok(name.into())
    }

    /// Open the project `name` in place of the session.  A project with
    /// unsaved changes is kept unless `discard` says otherwise.
    pub fn open(&self, name: &str, discard: bool, author: Author) -> Result<u64, String> {
        let _op = self.op()?;
        valid_name(name)?;
        let bytes = std::fs::read(self.path(name)).map_err(|e| match e.kind() {
            ErrorKind::NotFound => format!("there is no project named \"{name}\""),
            _ => format!("\"{name}\" cannot be read: {e}"),
        })?;
        let content = decode(&bytes)
            .map_err(|why| format!("\"{name}\" cannot be opened: {why}"))?
            .content;
        let saved = Some(Arc::new(content.project.clone()));
        let label = format!("Open \"{name}\"");
        let file = Some(fingerprint(&bytes));
        self.replace(
            content,
            Some(name.into()),
            saved,
            file,
            discard,
            author,
            &label,
        )
    }

    /// Start an empty project in place of the session.
    pub fn new_project(&self, discard: bool, author: Author) -> Result<u64, String> {
        let _op = self.op()?;
        let empty = Some(Arc::default());
        let label = "New project";
        self.replace(
            Content::default(),
            None,
            empty,
            None,
            discard,
            author,
            label,
        )
    }

    /// Write a copy of the project to `path`.  For the window only: no
    /// agent and no API call may name a path.
    pub fn export(&self, path: &Path, replace: bool) -> Result<(), String> {
        let _op = self.op()?;
        let (_, content) = self.snapshot(true)?;
        self.write(path, &content, Of::default(), replace)
            .map(|_| ())
            .map_err(|e| format!("{} was not written: {e}", path.display()))
    }

    /// Open the project file at `path` as a project without a name yet.
    /// For the window only, as [`Handle::export`].
    pub fn import(&self, path: &Path, discard: bool) -> Result<u64, String> {
        let _op = self.op()?;
        let bytes =
            std::fs::read(path).map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
        let content = decode(&bytes)
            .map_err(|why| format!("{} cannot be opened: {why}", path.display()))?
            .content;
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let label = format!("Import {file}");
        // Saved nowhere yet: it counts as unsaved until it is.
        self.replace(content, None, None, None, discard, Author::User, &label)
    }

    /// Before loading a plugin, checkpoint the session with the states the supervisor holds.
    /// It may run while a file operation is waiting for the supervisor.
    pub fn checkpoint(&self, session: &Session, states: Vec<Seed>) {
        if self.0.lock.is_none() {
            return;
        }
        let mut checkpoints = self.recovery();
        if session.project.rev < self.0.conductor.view().epoch() {
            return;
        }
        let content = Content::of(&session.project, &session.perf, states);
        match self.write_autosave(session.project.rev, self.changes(), content) {
            Ok(_) => *checkpoints += 1,
            Err(why) => log::warn!("projects: no autosave before a plugin starts: {why}"),
        }
    }

    /// Write the autosave if it would differ from the last one.  `true`
    /// when it wrote.
    pub fn autosave(&self) -> Result<bool, String> {
        if self.0.lock.is_none() {
            return Ok(false);
        }
        let _op = self.op()?;
        let changes = self.changes();
        let (rev, content, _recovery) = self.snapshot_for_recovery(false)?;
        self.write_autosave(rev, changes, content)
    }

    /// The engine's count of plugin state changes; 0 without an engine.
    fn changes(&self) -> u64 {
        self.0.engine.get().map_or(0, |(_, changes)| changes())
    }

    fn recovery(&self) -> MutexGuard<'_, u64> {
        self.0.recovery.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn op(&self) -> Result<Op<'_>, String> {
        let guard = self.0.op.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(expected) = self.1
            && self.0.conductor.view().epoch() != expected
        {
            return Err(conductor::REPLACED.into());
        }
        self.0.busy.store(true, Ordering::Release);
        Ok(Op {
            _one_at_a_time: guard,
            busy: &self.0.busy,
        })
    }

    /// The projects folder's write lock, which every instance takes.
    fn writers(&self) -> Result<std::fs::File, String> {
        let dir = self.0.home.join(PROJECTS);
        let failed = |e: std::io::Error| format!("{} cannot be locked: {e}", dir.display());
        std::fs::create_dir_all(&dir).map_err(failed)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(WRITERS))
            .map_err(failed)?;
        file.lock().map_err(failed)?;
        Ok(file)
    }

    fn path(&self, name: &str) -> PathBuf {
        let file = format!("{name}.{EXTENSION}");
        self.0.home.join(PROJECTS).join(file)
    }

    /// Whether the project differs from what its file holds.  Plugin
    /// states count by the engine's count of their changes, not by their
    /// bytes: those may differ from one capture to the next without
    /// anything having changed.
    fn dirty(&self, view: &View) -> bool {
        let changes = self.changes();
        let project = &view.session.project;
        let mut state = self.state();
        if changes != state.changes {
            return true;
        }
        if let Some((_, dirty)) = state.judged.filter(|(rev, _)| *rev == project.rev) {
            return dirty;
        }
        let now = Project {
            rev: 0,
            ..project.clone()
        };
        let dirty = match &state.saved {
            Some(saved) => **saved != now,
            None => true,
        };
        state.judged = Some((project.rev, dirty));
        dirty
    }

    /// Keep a checkpoint from overtaking this capture on its way to disk. A plugin
    /// can change state without a project edit, so repeat an unordered capture.
    fn snapshot_for_recovery(
        &self,
        strict: bool,
    ) -> Result<(u64, Content, MutexGuard<'_, u64>), String> {
        for _ in 0..ATTEMPTS {
            let before = *self.recovery();
            let (rev, content) = self.snapshot(strict)?;
            let checkpoints = self.recovery();
            let same_revision = self
                .state()
                .autosaved
                .as_ref()
                .is_some_and(|last| last.rev == rev);
            if *checkpoints == before || !same_revision {
                return Ok((rev, content, checkpoints));
            }
        }
        Err("plugin states kept changing during capture: save again".into())
    }

    /// The session and every plugin's state, of one revision.  Not
    /// `strict`: a plugin that does not give its state gives its last one.
    fn snapshot(&self, strict: bool) -> Result<(u64, Content), String> {
        let mut why = String::new();
        for _ in 0..ATTEMPTS {
            let view = self.0.conductor.view();
            let Session { project, perf } = &view.session;
            let states = match self.0.engine.get() {
                Some((states, _)) => states(project.rev, strict),
                // No plugin runs, so none has changed.
                None => Ok(view
                    .opened
                    .as_ref()
                    .map_or_else(Vec::new, |opened| kept(project, &opened.states))),
            };
            match states {
                Ok(states) => return Ok((project.rev, Content::of(project, perf, states))),
                // Most likely the project moved on while the plugins were asked.
                Err(e) => why = e,
            }
        }
        Err(format!("the plugins' states could not be read: {why}"))
    }

    /// Write `content` to `path`; the bytes written.
    fn write(
        &self,
        path: &Path,
        content: &Content,
        of: Of<'_>,
        replace: bool,
    ) -> std::io::Result<Vec<u8>> {
        let bytes = encode_of(content, of).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::paths::write_file(path, &bytes, replace)?;
        Ok(bytes)
    }

    /// The session once a take that just ended has landed in it, so that it
    /// is judged with the take; after [`LANDING`] the conductor refuses with
    /// [`TAKE_PENDING`].  A take still being recorded is not waited for.
    fn landed(&self) -> Arc<View> {
        let until = Instant::now() + LANDING;
        loop {
            let view = self.0.conductor.view();
            let recording = view.session.perf.playing && view.session.perf.record.is_some();
            let pending = self
                .0
                .conductor
                .shared()
                .take_pending
                .load(Ordering::Acquire);
            if recording || !pending || Instant::now() >= until {
                return view;
            }
            std::thread::sleep(LOOK);
        }
    }

    /// Make `content` the session.
    #[allow(clippy::too_many_arguments)]
    fn replace(
        &self,
        content: Content,
        name: Option<String>,
        saved: Option<Arc<Project>>,
        file: Option<u64>,
        discard: bool,
        author: Author,
        label: &str,
    ) -> Result<u64, String> {
        let view = self.landed();
        if view.session.perf.playing && view.session.perf.record.is_some() {
            return Err(RECORDING.into());
        }
        let checked_rev = view.session.project.rev;
        let discarding = if self.dirty(&view) {
            if !discard {
                return Err(UNSAVED.into());
            }
            // On disk before the open takes effect, or the open does not.
            let side = self.0.home.join(DISCARDING);
            let kept = self.snapshot(false).and_then(|(_, old)| {
                self.write(&side, &old, Of::default(), true)
                    .map_err(|e| e.to_string())
            });
            kept.map_err(|why| format!("the unsaved project could not be kept: {why}"))?;
            Some(side)
        } else {
            None
        };
        drop(view);
        // Keep the accepted file's plugin states until recovery can point at it.
        let recovery = self.autosaves().then(|| content.clone());
        let session = Session {
            project: content.project,
            perf: content.perf,
        };
        let _recovery = self.recovery();
        let changes = self.changes();
        let opened =
            self.0
                .conductor
                .open_at_revision(checked_rev, session, content.states, author, label);
        // An enqueued Open can still take effect until the conductor answers.
        let answer = opened.recv();
        if let Some(side) = discarding {
            let kept = self.0.home.join(DISCARDED);
            match answer {
                // A refused open keeps the previous discarded project.
                Ok(Err(_)) => {
                    let _ = std::fs::remove_file(side);
                }
                _ => match std::fs::rename(&side, &kept) {
                    Ok(()) => log::info!("projects: the discarded project is {}", kept.display()),
                    Err(e) => log::warn!(
                        "projects: the discarded project is {}, not {}: {e}",
                        side.display(),
                        kept.display()
                    ),
                },
            }
        }
        let rev = answer.map_err(|_| "the conductor did not answer".to_string())??;
        *self.state() = State {
            name,
            saved,
            file,
            changes,
            due: true,
            ..State::default()
        };
        log::info!("projects: {label}");
        if let Some(content) = recovery {
            self.write_autosave(rev, changes, content).map_err(|why| {
                format!("{label} took effect, but the recovery file was not saved: {why}")
            })?;
        }
        Ok(rev)
    }

    /// Write `content`, captured after the count of plugin state changes
    /// was `changes`, as the autosave unless it is what the autosave holds.
    fn write_autosave(&self, rev: u64, changes: u64, content: Content) -> Result<bool, String> {
        if self.0.lock.is_none() {
            return Ok(false);
        }
        // A pre-load checkpoint can capture an edit while a named save is in progress.
        let (rev, changes, content) = match &self.state().autosaved {
            Some(last) if last.rev > rev => (last.rev, last.changes, last.content.clone()),
            _ => (rev, changes, content),
        };
        let (name, unsaved, baseline) = {
            let state = self.state();
            let unsaved = match &state.saved {
                Some(saved) => **saved != content.project || changes != state.changes,
                None => true,
            };
            (state.name.clone(), unsaved, state.file)
        };
        let same = self.state().autosaved.as_ref().is_some_and(|last| {
            last.name == name
                && last.unsaved == unsaved
                && last.baseline == baseline
                && last.content == content
        });
        if !same {
            let path = self.0.home.join(AUTOSAVE);
            let of = Of {
                name: name.as_deref(),
                unsaved,
                baseline,
            };
            self.write(&path, &content, of, true)
                .map_err(|e| format!("{} was not written: {e}", path.display()))?;
        }
        let mut state = self.state();
        state.autosaved = Some(Autosaved {
            rev,
            changes,
            name,
            unsaved,
            baseline,
            content,
        });
        state.due = false;
        Ok(!same)
    }

    /// Open what the autosave holds: the session as it last was.
    fn reopen(&self) {
        let path = self.0.home.join(AUTOSAVE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            Err(e) => return log::error!("projects: {} cannot be read: {e}", path.display()),
        };
        let read = match decode(&bytes) {
            Ok(read) => read,
            Err(why) => {
                // The next autosave would write over the only copy there is.
                let kept = self.0.home.join(UNREADABLE);
                let moved = std::fs::rename(&path, &kept);
                return log::error!(
                    "projects: the last session cannot be reopened ({why}); its file is kept as \
                     {} ({moved:?})",
                    kept.display()
                );
            }
        };
        let file::Read {
            mut content,
            name,
            unsaved,
            baseline,
        } = read;
        // The named file as it is now: another instance may have saved it
        // since this session last did.
        let on_disk = name
            .as_deref()
            .and_then(|name| std::fs::read(self.path(name)).ok());
        let file_now = on_disk.as_deref().map(fingerprint);
        let named = on_disk
            .and_then(|bytes| decode(&bytes).ok())
            .map(|r| r.content);
        if let (false, Some(named)) = (unsaved, &named)
            && match baseline {
                Some(last) => Some(last) != file_now,
                None => named.project != content.project,
            }
        {
            // The named file changed, possibly only its plugin states.
            content = named.clone();
        }
        let label = match &name {
            Some(name) => format!("Reopen \"{name}\""),
            None => "Reopen the last session".into(),
        };
        let session = Session {
            project: content.project.clone(),
            perf: content.perf.clone(),
        };
        let opened = self
            .0
            .conductor
            .open(session, content.states.clone(), Author::User, &label);
        let Ok(rev) = opened.recv() else {
            return log::error!("projects: the conductor did not answer");
        };
        log::info!("projects: {label}");
        // What the project is compared with: its file as it is now, and
        // nothing when it has unsaved changes (they may be a plugin's
        // alone).  Those keep the file's fingerprint from before, so that a
        // plain save does not write over another instance's since (an
        // autosave without one counts as changed).
        let (saved, file) = if unsaved {
            (None, baseline)
        } else {
            (Some(Arc::new(content.project.clone())), file_now)
        };
        *self.state() = State {
            saved,
            file,
            autosaved: Some(Autosaved {
                rev,
                changes: self.changes(),
                name: name.clone(),
                unsaved,
                baseline,
                content,
            }),
            name,
            ..State::default()
        };
    }

    /// Whether the autosave thread should write now: something asked for
    /// it, a plugin came or went, or a minute passed since the last look
    /// and the project or a plugin's state changed.
    fn due(&self, minute: bool) -> bool {
        let changes = self.changes();
        let view = self.0.conductor.view();
        let project = &view.session.project;
        let state = self.state();
        let Some(last) = &state.autosaved else {
            return state.due || (minute && *project != Project::default());
        };
        if state.due {
            return true;
        }
        let moved = last.rev != project.rev || last.changes != changes;
        moved && (minute || slots(&last.content.project) != slots(project))
    }
}

/// Take the lock file of the data folder, if nobody has it.
fn lock(home: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(home).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join(LOCK))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Keeps the autosave up to date until the last [`Handle`] is gone.
fn autosaver(inner: Weak<Inner>) {
    let mut looked = Instant::now();
    loop {
        std::thread::sleep(TICK);
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let handle = Handle(inner, None);
        let minute = looked.elapsed() >= EVERY;
        if !handle.due(minute) {
            continue;
        }
        looked = Instant::now();
        if let Err(why) = handle.autosave() {
            // Not again before a minute has passed.
            handle.state().due = false;
            log::warn!("projects: no autosave: {why}");
        }
    }
}
