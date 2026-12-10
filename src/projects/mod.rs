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
use file::{Content, EXTENSION, decode, encode, kept, slots, valid_name};

/// Where the named projects are, inside the data folder.
const PROJECTS: &str = "projects";
/// The session as it last was: reopened at start, also after a crash.
const AUTOSAVE: &str = "autosave.kmproj";
/// The project that was last thrown away unsaved; import it to have it back.
const DISCARDED: &str = "discarded.kmproj";
/// An autosave that could not be read, kept so that nothing writes over it.
const UNREADABLE: &str = "autosave.unreadable.kmproj";
/// Held by the one instance the autosave belongs to.
const LOCK: &str = "autosave.lock";
/// How often the autosave is written while the project changes.
const EVERY: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(1);
/// How long the conductor may take to open a project.
const WAIT: Duration = Duration::from_secs(10);
/// How often a save asks the plugins again when the project moved on.
const ATTEMPTS: usize = 3;

/// Why a project with unsaved changes is not replaced.
pub const UNSAVED: &str = "the project has unsaved changes: save it first";
/// Why a project is not replaced while a take is recorded: an unfinished
/// take is in no project yet, so it would be lost.
pub const RECORDING: &str = "a take is being recorded: stop the song first";

/// Every plugin's state of the project at a revision: the engine's
/// [`Supervisor::project_states`](crate::engine::supervisor::Supervisor::project_states).
pub type States = Arc<dyn Fn(u64) -> Result<Vec<Seed>, String> + Send + Sync>;

/// Which project is open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `None`: it was never saved under a name.
    pub name: Option<String>,
    /// It differs from what its file holds (or, without a file, from an
    /// empty project).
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
    engine: OnceLock<States>,
    /// One operation at a time: held across files, the plugins and the
    /// conductor on purpose.  None of them calls back into here.
    op: Mutex<()>,
    busy: AtomicBool,
    state: Mutex<State>,
    /// The autosave is this instance's while it holds the lock file.
    lock: Option<std::fs::File>,
}

#[derive(Default)]
struct State {
    name: Option<String>,
    /// What the project's own file holds; `None` without a file, or when
    /// an autosave came back that held more than its file.
    saved: Option<Arc<Project>>,
    autosaved: Option<Autosaved>,
    /// Whether the project differs from `saved`, as judged at a revision.
    judged: Option<(u64, bool)>,
    /// Write the autosave at the next tick, whatever the clock says.
    due: bool,
}

/// What the autosave holds, and the revision it was taken at.
struct Autosaved {
    rev: u64,
    name: Option<String>,
    unsaved: bool,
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
                op: Mutex::new(()),
                busy: AtomicBool::new(false),
                state: Mutex::new(State::default()),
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

    /// Where plugin states come from, once an engine runs.  Without one a
    /// save keeps the states the project was opened with.
    pub fn engine(&self, states: States) {
        let _ = self.0.engine.set(states);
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
        self.save_locked(&name, true)
    }

    /// Save the project as `name` from now on.  Another project of that
    /// name is kept unless `replace` says otherwise.
    pub fn save_as(&self, name: &str, replace: bool) -> Result<String, String> {
        let _op = self.op()?;
        valid_name(name)?;
        self.save_locked(name, replace)
    }

    fn save_locked(&self, name: &str, replace: bool) -> Result<String, String> {
        let own = self.state().name.as_deref() == Some(name);
        let (rev, content) = self.snapshot()?;
        self.write(&self.path(name), &content, None, false, replace || own)
            .map_err(|e| match e.kind() {
                ErrorKind::AlreadyExists => format!("there is a project named \"{name}\" already"),
                _ => format!("\"{name}\" was not saved: {e}"),
            })?;
        {
            let mut state = self.state();
            state.name = Some(name.into());
            state.saved = Some(Arc::new(content.project.clone()));
            state.judged = None;
        }
        log::info!("projects: saved \"{name}\"");
        // The autosave is what opens at the next start: it must not be
        // older than the file.
        if let Err(why) = self.write_autosave(rev, content) {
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
        self.replace(content, Some(name.into()), saved, discard, author, &label)
    }

    /// Start an empty project in place of the session.
    pub fn new_project(&self, discard: bool, author: Author) -> Result<u64, String> {
        let _op = self.op()?;
        self.replace(
            Content::default(),
            None,
            None,
            discard,
            author,
            "New project",
        )
    }

    /// Write a copy of the project to `path`.  For the window only: no
    /// agent and no API call may name a path.
    pub fn export(&self, path: &Path, replace: bool) -> Result<(), String> {
        let _op = self.op()?;
        let (_, content) = self.snapshot()?;
        self.write(path, &content, None, false, replace)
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
        self.replace(content, None, None, discard, Author::User, &label)
    }

    /// Write the autosave if it would differ from the last one.  `true`
    /// when it wrote.
    pub fn autosave(&self) -> Result<bool, String> {
        if self.0.lock.is_none() {
            return Ok(false);
        }
        let _op = self.op()?;
        let (rev, content) = self.snapshot()?;
        self.write_autosave(rev, content)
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

    fn path(&self, name: &str) -> PathBuf {
        let file = format!("{name}.{EXTENSION}");
        self.0.home.join(PROJECTS).join(file)
    }

    /// Whether the project differs from what its file holds.  Plugin
    /// states are left out: their bytes may differ from one capture to
    /// the next without anything having changed.
    fn dirty(&self, view: &View) -> bool {
        let project = &view.session.project;
        let mut state = self.state();
        if let Some((_, dirty)) = state.judged.filter(|(rev, _)| *rev == project.rev) {
            return dirty;
        }
        let now = Project {
            rev: 0,
            ..project.clone()
        };
        let dirty = match &state.saved {
            Some(saved) => **saved != now,
            None => now != Project::default(),
        };
        state.judged = Some((project.rev, dirty));
        dirty
    }

    /// The session and every plugin's state, of one revision.
    fn snapshot(&self) -> Result<(u64, Content), String> {
        let mut why = String::new();
        for _ in 0..ATTEMPTS {
            let view = self.0.conductor.view();
            let Session { project, perf } = &view.session;
            let states = match self.0.engine.get() {
                Some(states) => states(project.rev),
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

    fn write(
        &self,
        path: &Path,
        content: &Content,
        name: Option<&str>,
        unsaved: bool,
        replace: bool,
    ) -> std::io::Result<()> {
        let bytes = encode(content, name, unsaved).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::paths::write_file(path, &bytes, replace)
    }

    /// Make `content` the session.
    fn replace(
        &self,
        content: Content,
        name: Option<String>,
        saved: Option<Arc<Project>>,
        discard: bool,
        author: Author,
        label: &str,
    ) -> Result<u64, String> {
        let view = self.0.conductor.view();
        if view.session.perf.playing && view.session.perf.record.is_some() {
            return Err(RECORDING.into());
        }
        if self.dirty(&view) {
            if !discard {
                return Err(UNSAVED.into());
            }
            // What is thrown away can be had back by importing this file.
            let kept = self.0.home.join(DISCARDED);
            let written = self.snapshot().and_then(|(_, old)| {
                self.write(&kept, &old, None, false, true)
                    .map_err(|e| e.to_string())
            });
            match written {
                Ok(()) => log::info!("projects: the discarded project is {}", kept.display()),
                Err(why) => log::warn!("projects: the discarded project was not kept: {why}"),
            }
        }
        drop(view);
        let session = Session {
            project: content.project,
            perf: content.perf,
        };
        // shortcut: an edit that lands between the check above and this
        // open goes with the old project, make the conductor compare the
        // revision if that ever loses more than a moment of an agent's work.
        let opened = self
            .0
            .conductor
            .open(session, content.states, author, label);
        let rev = opened
            .recv_timeout(WAIT)
            .map_err(|_| "the conductor did not answer".to_string())?;
        *self.state() = State {
            name,
            saved,
            due: true,
            ..State::default()
        };
        log::info!("projects: {label}");
        Ok(rev)
    }

    /// Write `content` as the autosave unless it is what the autosave holds.
    fn write_autosave(&self, rev: u64, content: Content) -> Result<bool, String> {
        if self.0.lock.is_none() {
            return Ok(false);
        }
        let (name, unsaved) = {
            let state = self.state();
            let unsaved = match &state.saved {
                Some(saved) => **saved != content.project,
                None => content.project != Project::default(),
            };
            (state.name.clone(), unsaved)
        };
        let same = self.state().autosaved.as_ref().is_some_and(|last| {
            last.name == name && last.unsaved == unsaved && last.content == content
        });
        if !same {
            let path = self.0.home.join(AUTOSAVE);
            self.write(&path, &content, name.as_deref(), unsaved, true)
                .map_err(|e| format!("{} was not written: {e}", path.display()))?;
        }
        let mut state = self.state();
        state.autosaved = Some(Autosaved {
            rev,
            name,
            unsaved,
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
            content,
            name,
            unsaved,
        } = read;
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
        let Ok(rev) = opened.recv_timeout(WAIT) else {
            return log::error!("projects: the conductor did not answer");
        };
        log::info!("projects: {label}");
        *self.state() = State {
            saved: (!unsaved).then(|| Arc::new(content.project.clone())),
            autosaved: Some(Autosaved {
                rev,
                name: name.clone(),
                unsaved,
                content,
            }),
            name,
            ..State::default()
        };
    }

    /// Whether the autosave thread should write now: something asked for
    /// it, a plugin came or went, or a minute passed since the last look
    /// and the project changed.
    fn due(&self, minute: bool) -> bool {
        let view = self.0.conductor.view();
        let project = &view.session.project;
        let state = self.state();
        let Some(last) = &state.autosaved else {
            return state.due || (minute && *project != Project::default());
        };
        if state.due {
            return true;
        }
        last.rev != project.rev && (minute || slots(&last.content.project) != slots(project))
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
