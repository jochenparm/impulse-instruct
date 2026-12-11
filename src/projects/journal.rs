//! Background git-backed project journal.
//!
//! Writes a readable project folder (and commits to `refs/heads/main` through
//! masked git plumbing when git 2.36 or newer is available) on a dedicated
//! background thread.  The conductor submits changes without waiting, and git
//! errors or a full disk never block editing or in-memory undo.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};

use super::file::{Content, kept};
use super::folder::{Files, is_local, read};
use super::{Changes, States};
use crate::command::digest::LogEntry;
use crate::command::{Author, Session};
use crate::engine::supervisor::{Seed, SlotKey};

/// Minimum system git version required to run plumbing commits.
pub const MIN_GIT_VERSION: (u32, u32) = (2, 36);
/// Plugin states larger than 1 MiB commit only at checkpoints, open and close.
pub const LARGE_STATE_BYTES: usize = 1024 * 1024;
/// Default number of commits between stopped-only `git gc` runs.
pub const DEFAULT_GC_THRESHOLD: u64 = 500;
const STATE_POLL: Duration = Duration::from_secs(1);

const LOCK_FILE: &str = "local/journal.lock";

/// Events handed to the journal thread without blocking the caller.
pub enum JournalEvent {
    Landed {
        session: Session,
        entry: LogEntry,
        /// `Some` when a whole project replaced the session (`open` / `reopen`).
        opened: Option<Vec<Seed>>,
    },
    Transport {
        playing: bool,
    },
    SlotState {
        rev: u64,
        slot: SlotKey,
        plugin: String,
        bytes: Vec<u8>,
        force: bool,
    },
    Checkpoint {
        rev: u64,
        label: String,
        session: Session,
        states: Vec<Seed>,
    },
    Flush(Sender<Result<(), String>>),
    Close(Vec<Seed>, Sender<Result<(), String>>),
}

/// What the journal is doing and whether history is active.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JournalStatus {
    pub dir: PathBuf,
    pub history_enabled: bool,
    pub git_version: Option<(u32, u32)>,
    pub history_off_reason: Option<String>,
    pub last_error: Option<String>,
    pub head_oid: Option<String>,
    pub committed: u64,
    pub commits_since_gc: u64,
}

/// Recovered folder state when reopening an existing journal folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub content: Content,
    pub head_oid: Option<String>,
    pub rev: u64,
    pub label: String,
    pub lines: Vec<String>,
}

/// Settings for [`Journal::start_with`], mainly for tests.
#[derive(Clone, Debug)]
pub struct JournalOpts {
    pub git_bin: PathBuf,
    pub gc_threshold: u64,
    pub timestamp: Option<u64>,
}

impl Default for JournalOpts {
    fn default() -> Self {
        Self {
            git_bin: PathBuf::from("git"),
            gc_threshold: DEFAULT_GC_THRESHOLD,
            timestamp: None,
        }
    }
}

/// Non-blocking handle to the background journal thread.
#[derive(Clone)]
pub struct JournalHandle {
    tx: Sender<JournalEvent>,
    status: Arc<RwLock<JournalStatus>>,
    recovered: Option<Arc<Recovered>>,
    engine: Arc<std::sync::OnceLock<(States, Changes)>>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
}

pub struct Journal;

impl Journal {
    /// Start the background journal on `dir` using system `git`.
    pub fn start(dir: PathBuf) -> JournalHandle {
        Self::start_with(dir, JournalOpts::default())
    }

    /// Start the background journal on `dir` with explicit options.
    pub fn start_with(dir: PathBuf, opts: JournalOpts) -> JournalHandle {
        let local_dir = dir.join("local");
        let lock = try_lock_folder(&local_dir, &dir.join(LOCK_FILE));
        if lock.is_none() {
            let reason = format!(
                "{} is used by another instance or cannot be written",
                dir.display()
            );
            log::warn!("journal: {reason}; shadow folder is off");
            return dormant_handle(dir, reason);
        }

        let probe = probe_git(&opts.git_bin);
        let (history_enabled, git_version, history_off_reason) = match probe {
            Ok(ver) if git_supported(ver) => (true, Some(ver), None),
            Ok(ver) => {
                let why = format!(
                    "git {}.{} is older than {}.{}; folder will be written without history",
                    ver.0, ver.1, MIN_GIT_VERSION.0, MIN_GIT_VERSION.1
                );
                log::warn!("journal: {why}");
                (false, Some(ver), Some(why))
            }
            Err(why) => {
                let msg = format!("{why}; folder will be written without history");
                log::warn!("journal: {msg}");
                (false, None, Some(msg))
            }
        };

        let recovered = match recover_locked(&dir, &opts.git_bin, history_enabled) {
            Ok(rec) => rec,
            Err(why) => {
                log::warn!("journal: could not reopen {}: {why}", dir.display());
                None
            }
        };
        let initial_head = recovered.as_ref().and_then(|r| r.head_oid.clone());
        let status = Arc::new(RwLock::new(JournalStatus {
            dir: dir.clone(),
            history_enabled,
            git_version,
            history_off_reason,
            last_error: None,
            head_oid: initial_head.clone(),
            committed: 0,
            commits_since_gc: 0,
        }));

        let (tx, rx) = unbounded();
        let initial_files = recovered
            .as_ref()
            .and_then(|r| super::folder::files(&r.content).ok())
            .unwrap_or_default();
        let initial_states = recovered
            .as_ref()
            .map(|r| r.content.states.clone())
            .unwrap_or_default();

        let status_bg = status.clone();
        let recovered_arc = recovered.map(Arc::new);
        let engine = Arc::new(std::sync::OnceLock::new());
        let engine_bg = engine.clone();
        let handle = std::thread::Builder::new()
            .name("journal".into())
            .spawn(move || {
                let _hold_lock = lock;
                let worker = Worker {
                    dir,
                    opts,
                    history_enabled,
                    status: status_bg,
                    engine: engine_bg,
                    last_changes: 0,
                    prev_files: initial_files,
                    dirty_paths: BTreeSet::new(),
                    last_states: initial_states,
                    head_oid: initial_head,
                    repo_ready: false,
                    playing: false,
                    commits_since_gc: 0,
                };
                worker.run(rx);
            })
            .ok();

        if handle.is_none() {
            log::error!("journal: failed to spawn background thread");
            return dormant_handle(
                status.read().unwrap_or_else(|e| e.into_inner()).dir.clone(),
                "failed to spawn journal thread".into(),
            );
        }

        JournalHandle {
            tx,
            status,
            recovered: recovered_arc,
            engine,
            worker: Arc::new(Mutex::new(handle)),
        }
    }
}

impl JournalHandle {
    pub fn sender(&self) -> Sender<JournalEvent> {
        self.tx.clone()
    }

    /// Attach plugin state capture (`project_states_last_known` and
    /// `state_changes`), polled on the journal thread when settled.
    pub fn engine(&self, states: States, changes: Changes) {
        let _ = self.engine.set((states, changes));
    }

    pub fn status(&self) -> JournalStatus {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Snapshot recovered from disk on [`Journal::start`], if any existed.
    pub fn recovered(&self) -> Option<&Recovered> {
        self.recovered.as_deref()
    }

    /// Submit a non-blocking flush marker and wait up to `timeout` for all
    /// prior events to finish writing.
    pub fn flush(&self, timeout: Duration) -> Result<(), String> {
        let (reply, rx) = bounded(1);
        if self.tx.send(JournalEvent::Flush(reply)).is_err() {
            return Ok(());
        }
        rx.recv_timeout(timeout)
            .map_err(|_| "journal flush timed out".to_string())?
    }

    /// Flush pending events (forcing any held >1 MiB plugin states), and wait
    /// for the background thread to stop.
    pub fn close(&self, final_states: Vec<Seed>, timeout: Duration) {
        let (reply, rx) = bounded(1);
        if self
            .tx
            .send(JournalEvent::Close(final_states, reply))
            .is_ok()
        {
            let _ = rx.recv_timeout(timeout);
        }
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

fn dormant_handle(dir: PathBuf, reason: String) -> JournalHandle {
    let (tx, _rx) = unbounded();
    let status = Arc::new(RwLock::new(JournalStatus {
        dir,
        history_enabled: false,
        git_version: None,
        history_off_reason: Some(reason),
        last_error: None,
        head_oid: None,
        committed: 0,
        commits_since_gc: 0,
    }));
    JournalHandle {
        tx,
        status,
        recovered: None,
        engine: Arc::new(std::sync::OnceLock::new()),
        worker: Arc::new(Mutex::new(None)),
    }
}

/// Reopen an existing journal folder on disk after an ungraceful exit (`SIGKILL`),
/// locking `local/journal.lock` for the recovery read.
pub fn reopen_repo(dir: &Path) -> Result<Option<Recovered>, String> {
    reopen_repo_with(dir, Path::new("git"))
}

pub fn reopen_repo_with(dir: &Path, git_bin: &Path) -> Result<Option<Recovered>, String> {
    let local_dir = dir.join("local");
    let lock_path = dir.join(LOCK_FILE);
    // A sibling `fork()`..`exec()` window can briefly duplicate an `O_CLOEXEC`
    // descriptor before `exec` closes it; retry briefly before concluding locked.
    let mut lock = None;
    for attempt in 0..6 {
        lock = try_lock_folder(&local_dir, &lock_path);
        if lock.is_some() || attempt == 5 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _lock = lock.ok_or_else(|| format!("{} is locked by a running instance", dir.display()))?;
    let history = probe_git(git_bin).is_ok_and(git_supported);
    recover_locked(dir, git_bin, history)
}

fn recover_locked(
    dir: &Path,
    git_bin: &Path,
    history_on: bool,
) -> Result<Option<Recovered>, String> {
    if !dir.exists() {
        return Ok(None);
    }
    clean_stale_temps(dir);
    if history_on && dir.join(".git").exists() {
        clean_stale_git_locks(dir);
        let has_head = run_git(
            git_cmd(git_bin, dir, &["rev-parse", "--verify", "--quiet", "HEAD"]),
            None,
        )
        .is_ok();
        if !has_head {
            clean_uncommitted_worktree(dir);
            return Ok(None);
        }
        ensure_exclude(dir)?;
        run_git(
            git_cmd(git_bin, dir, &["reset", "--hard", "--quiet", "HEAD"]),
            None,
        )?;
        run_git(
            git_cmd(git_bin, dir, &["clean", "-fdq", "-e", "/local"]),
            None,
        )?;
        let head_raw = run_git(git_cmd(git_bin, dir, &["rev-parse", "HEAD"]), None)?;
        let head_oid = String::from_utf8_lossy(&head_raw).trim().to_owned();
        let msg_raw = run_git(
            git_cmd(git_bin, dir, &["log", "-1", "--format=%B", "HEAD"]),
            None,
        )?;
        let msg = String::from_utf8_lossy(&msg_raw);
        let (label, lines, rev) = parse_commit_message(&msg).unwrap_or_else(|| {
            (
                msg.lines().next().unwrap_or("Recovered").to_owned(),
                Vec::new(),
                0,
            )
        });
        let content = load_commit(git_bin, dir, "HEAD")?;
        return Ok(Some(Recovered {
            content,
            head_oid: Some(head_oid),
            rev,
            label,
            lines,
        }));
    }

    if dir.join("kapellmeister.json").exists() {
        let content = load_worktree(dir)?;
        return Ok(Some(Recovered {
            content,
            head_oid: None,
            rev: 0,
            label: "Recovered folder".into(),
            lines: Vec::new(),
        }));
    }
    Ok(None)
}

struct Worker {
    dir: PathBuf,
    opts: JournalOpts,
    history_enabled: bool,
    status: Arc<RwLock<JournalStatus>>,
    engine: Arc<std::sync::OnceLock<(States, Changes)>>,
    last_changes: u64,
    prev_files: Files,
    dirty_paths: BTreeSet<String>,
    last_states: Vec<Seed>,
    head_oid: Option<String>,
    repo_ready: bool,
    playing: bool,
    commits_since_gc: u64,
}

impl Worker {
    fn run(mut self, rx: Receiver<JournalEvent>) {
        let mut last_session: Option<Session> = None;
        let mut last_rev = 0u64;
        loop {
            let ev = match rx.recv_timeout(STATE_POLL) {
                Ok(ev) => ev,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.poll_settled_states(last_session.as_ref(), last_rev);
                    continue;
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            };
            match ev {
                JournalEvent::Landed {
                    session,
                    entry,
                    opened,
                } => {
                    self.playing = session.perf.playing;
                    last_rev = entry.rev;
                    if let Some(states) = opened {
                        self.last_states = kept(&session.project, &states);
                    } else {
                        self.last_states = kept(&session.project, &self.last_states);
                    }
                    last_session = Some(session.clone());
                    let res = self.commit_session(
                        &session,
                        &entry.author,
                        &entry.label,
                        &entry.lines,
                        entry.rev,
                        false,
                    );
                    self.record_outcome(res);
                }
                JournalEvent::Transport { playing } => {
                    self.playing = playing;
                }
                JournalEvent::SlotState {
                    rev,
                    slot,
                    plugin,
                    bytes,
                    force,
                } => {
                    if !keep_state(bytes.len(), force) {
                        continue;
                    }
                    let next_states = merge_states(&self.last_states, slot, &plugin, &bytes);
                    if next_states == self.last_states {
                        continue;
                    }
                    self.last_states = next_states;
                    last_rev = last_rev.max(rev);
                    if let Some(session) = &last_session {
                        let res = self.commit_session(
                            session,
                            &Author::User,
                            "Update plugin sounds",
                            &["Update plugin sounds".into()],
                            last_rev,
                            false,
                        );
                        self.record_outcome(res);
                    }
                }
                JournalEvent::Checkpoint {
                    rev,
                    label,
                    session,
                    states,
                } => {
                    self.playing = session.perf.playing;
                    last_rev = rev;
                    self.last_states = kept(&session.project, &states);
                    last_session = Some(session.clone());
                    let res = self.commit_session(
                        &session,
                        &Author::User,
                        &label,
                        std::slice::from_ref(&label),
                        rev,
                        true,
                    );
                    self.record_outcome(res);
                }
                JournalEvent::Flush(reply) => {
                    let err = self
                        .status
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .last_error
                        .clone();
                    let _ = reply.send(match err {
                        Some(e) => Err(e),
                        None => Ok(()),
                    });
                }
                JournalEvent::Close(final_states, reply) => {
                    if !final_states.is_empty()
                        && let Some(session) = &last_session
                    {
                        let next_states = kept(&session.project, &final_states);
                        if next_states != self.last_states {
                            self.last_states = next_states;
                            let res = self.commit_session(
                                session,
                                &Author::User,
                                "Close session",
                                &["Close session".into()],
                                last_rev,
                                true,
                            );
                            self.record_outcome(res);
                        }
                    }
                    let err = self
                        .status
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .last_error
                        .clone();
                    let _ = reply.send(match err {
                        Some(e) => Err(e),
                        None => Ok(()),
                    });
                    break;
                }
            }

            if self.history_enabled
                && rx.is_empty()
                && should_gc(self.playing, self.commits_since_gc, self.opts.gc_threshold)
            {
                if let Err(why) = run_git(
                    git_cmd(&self.opts.git_bin, &self.dir, &["gc", "--quiet"]),
                    None,
                ) {
                    self.record_outcome(Err(why));
                } else {
                    self.commits_since_gc = 0;
                    self.status
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .commits_since_gc = 0;
                }
            }
        }
    }

    fn poll_settled_states(&mut self, last_session: Option<&Session>, last_rev: u64) {
        let Some((states_fn, changes_fn)) = self.engine.get() else {
            return;
        };
        let count = changes_fn();
        if count == self.last_changes {
            return;
        }
        let Some(session) = last_session else {
            self.last_changes = count;
            return;
        };
        let Ok(captured) = states_fn(session.project.rev, false) else {
            return;
        };
        self.last_changes = count;
        let next_states = kept(&session.project, &captured);
        let filtered: Vec<Seed> = next_states
            .iter()
            .filter(|(slot, _, bytes)| {
                keep_state(bytes.len(), false)
                    || self
                        .prev_files
                        .contains_key(&super::folder::state_path(*slot))
            })
            .cloned()
            .collect();
        if filtered == self.last_states {
            return;
        }
        self.last_states = filtered;
        let res = self.commit_session(
            session,
            &Author::User,
            "Update plugin sounds",
            &["Update plugin sounds".into()],
            last_rev,
            false,
        );
        self.record_outcome(res);
    }

    fn record_outcome(&self, res: Result<(), String>) {
        let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
        match res {
            Ok(()) => {
                status.last_error = None;
                status.head_oid = self.head_oid.clone();
                status.commits_since_gc = self.commits_since_gc;
            }
            Err(why) => {
                log::error!("journal: {why}");
                status.last_error = Some(why);
            }
        }
    }

    fn ensure_repo(&mut self) -> Result<(), String> {
        if self.repo_ready {
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
        if self.history_enabled {
            if !self.dir.join(".git").exists() {
                run_git(
                    git_cmd(
                        &self.opts.git_bin,
                        &self.dir,
                        &["init", "--quiet", "-b", "main"],
                    ),
                    None,
                )?;
            }
            ensure_exclude(&self.dir)?;
        }
        self.repo_ready = true;
        Ok(())
    }

    fn commit_session(
        &mut self,
        session: &Session,
        author: &Author,
        label: &str,
        lines: &[String],
        rev: u64,
        force_large_states: bool,
    ) -> Result<(), String> {
        self.ensure_repo()?;
        let filtered_states: Vec<Seed> = self
            .last_states
            .iter()
            .filter(|(slot, _, bytes)| {
                keep_state(bytes.len(), force_large_states)
                    || self
                        .prev_files
                        .contains_key(&super::folder::state_path(*slot))
            })
            .cloned()
            .collect();
        let content = Content::of(&session.project, &session.perf, filtered_states);
        let next = super::folder::files(&content)?;

        let diff = diff_non_local(&self.prev_files, &next);
        for (path, bytes) in diff.writes {
            let full = self.dir.join(&path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            atomic_write(&full, &bytes).map_err(|e| format!("write {}: {e}", full.display()))?;
            self.dirty_paths.insert(path.clone());
            self.prev_files.insert(path, bytes);
        }
        for path in diff.removals {
            let full = self.dir.join(&path);
            let _ = std::fs::remove_file(&full);
            prune_empty_parents(&self.dir, &full);
            self.dirty_paths.insert(path.clone());
            self.prev_files.remove(&path);
        }

        if self.history_enabled {
            let mut index_paths = Vec::new();
            for path in &self.dirty_paths {
                index_paths.extend_from_slice(path.as_bytes());
                index_paths.push(0);
            }
            if !index_paths.is_empty() {
                run_git(
                    git_cmd(
                        &self.opts.git_bin,
                        &self.dir,
                        &["update-index", "--add", "--remove", "-z", "--stdin"],
                    ),
                    Some(&index_paths),
                )?;
            }
            let tree_raw = run_git(
                git_cmd(&self.opts.git_bin, &self.dir, &["write-tree"]),
                None,
            )?;
            let tree = String::from_utf8_lossy(&tree_raw).trim().to_owned();

            let (name, email) = author_identity(author);
            let msg = commit_message(label, lines, rev);
            let mut commit_cmd = git_cmd(&self.opts.git_bin, &self.dir, &["commit-tree", &tree]);
            if let Some(parent) = &self.head_oid {
                commit_cmd.args(["-p", parent]);
            }
            let ts = self.opts.timestamp.unwrap_or_else(unix_now);
            let date = format!("{ts} +0000");
            commit_cmd
                .args(["-m", &msg])
                .env("GIT_AUTHOR_NAME", &name)
                .env("GIT_AUTHOR_EMAIL", &email)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_NAME", "Kapellmeister")
                .env("GIT_COMMITTER_EMAIL", "journal@kapellmeister.invalid")
                .env("GIT_COMMITTER_DATE", &date);
            let commit_raw = run_git(commit_cmd, None)?;
            let commit = String::from_utf8_lossy(&commit_raw).trim().to_owned();

            let mut ref_cmd = git_cmd(
                &self.opts.git_bin,
                &self.dir,
                &["update-ref", "refs/heads/main", &commit],
            );
            if let Some(parent) = &self.head_oid {
                ref_cmd.arg(parent);
            }
            run_git(ref_cmd, None)?;
            self.head_oid = Some(commit);
            self.dirty_paths.clear();
            self.commits_since_gc += 1;
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .committed += 1;
        }
        // `local/` files stay outside git and update only after a commit succeeds.
        write_local_files(&self.dir, &self.prev_files, &next)?;
        self.prev_files.retain(|k, _| !is_local(k));
        for (k, v) in next {
            if is_local(&k) {
                self.prev_files.insert(k, v);
            }
        }
        Ok(())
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

/// Parse `"git version X.Y..."` into `(major, minor)`.
pub fn parse_git_version(output: &str) -> Option<(u32, u32)> {
    let rest = output.trim().strip_prefix("git version ")?;
    let mut parts = rest.split(['.', ' ', '-', '\r', '\n']);
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// Whether `version` meets Kapellmeister's minimum git requirement (`>= 2.36`).
pub fn git_supported(version: (u32, u32)) -> bool {
    version >= MIN_GIT_VERSION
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
    let trimmed = msg.trim_end();
    let (head_and_body, rev_line) = trimmed.rsplit_once("\n\nRevision: ")?;
    let rev: u64 = rev_line.trim().parse().ok()?;
    let (label, lines) = match head_and_body.split_once("\n\n") {
        Some((label, body)) => (label.to_owned(), body.lines().map(str::to_owned).collect()),
        None => (head_and_body.to_owned(), Vec::new()),
    };
    Some((label, lines, rev))
}

/// Whether background `git gc` may run now: only while stopped and past `threshold`.
pub fn should_gc(playing: bool, commits_since_gc: u64, threshold: u64) -> bool {
    !playing && threshold > 0 && commits_since_gc >= threshold
}

/// Whether a plugin state of `bytes_len` should be committed now.
pub fn keep_state(bytes_len: usize, force: bool) -> bool {
    force || bytes_len <= LARGE_STATE_BYTES
}

/// Replace or insert `slot`'s state into `existing`, keeping slot ordering stable.
pub fn merge_states(existing: &[Seed], slot: SlotKey, plugin: &str, bytes: &[u8]) -> Vec<Seed> {
    let mut next: Vec<Seed> = existing
        .iter()
        .filter(|(k, _, _)| *k != slot)
        .cloned()
        .collect();
    next.push((slot, plugin.to_owned(), bytes.to_vec()));
    next.sort_by_key(|(k, _, _)| *k);
    next
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn try_lock_folder(local_dir: &Path, lock_path: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(local_dir).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".kapellmeister-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::File::create_new(&temp)?;
    let res = file
        .write_all(bytes)
        .and_then(|()| std::fs::rename(&temp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    res
}

fn write_local_files(dir: &Path, prev: &Files, next: &Files) -> Result<(), String> {
    for (path, bytes) in next {
        if is_local(path) && prev.get(path) != Some(bytes) {
            let full = dir.join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            atomic_write(&full, bytes).map_err(|e| format!("write {}: {e}", full.display()))?;
        }
    }
    for path in prev.keys() {
        if is_local(path) && !next.contains_key(path) {
            let _ = std::fs::remove_file(dir.join(path));
        }
    }
    Ok(())
}

fn prune_empty_parents(root: &Path, file: &Path) {
    let mut cur = file.parent();
    while let Some(dir) = cur {
        if dir == root {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn probe_git(git_bin: &Path) -> Result<(u32, u32), String> {
    let out = Command::new(git_bin)
        .arg("--version")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("git cannot run ({e})"))?;
    if !out.status.success() {
        return Err(format!("git --version exited with {}", out.status));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_git_version(&text).ok_or_else(|| format!("unrecognized git version: {}", text.trim()))
}

fn git_cmd(git_bin: &Path, repo: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(git_bin);
    cmd.arg("-C")
        .arg(repo)
        .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn run_git(mut cmd: Command, stdin_bytes: Option<&[u8]>) -> Result<Vec<u8>, String> {
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("git failed to start: {e}"))?;
    if let Some(bytes) = stdin_bytes {
        let mut stdin = child.stdin.take().ok_or("missing git stdin")?;
        stdin
            .write_all(bytes)
            .map_err(|e| format!("git stdin failed: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git wait failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git failed ({}): {}", out.status, err.trim()));
    }
    Ok(out.stdout)
}

fn ensure_exclude(repo: &Path) -> Result<(), String> {
    let exclude = repo.join(".git/info/exclude");
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !current
        .lines()
        .any(|l| l.trim() == "local/" || l.trim() == "/local/")
    {
        let mut updated = current;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str("/local/\n");
        atomic_write(&exclude, updated.as_bytes()).map_err(|e| format!("exclude: {e}"))?;
    }
    Ok(())
}

fn clean_stale_git_locks(repo: &Path) {
    for rel in [
        ".git/index.lock",
        ".git/HEAD.lock",
        ".git/refs/heads/main.lock",
        ".git/packed-refs.lock",
        ".git/gc.pid",
    ] {
        let _ = std::fs::remove_file(repo.join(rel));
    }
}

fn clean_stale_temps(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if entry.file_name().to_string_lossy().ends_with(".tmp")
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with(".kapellmeister-")
        {
            let _ = std::fs::remove_file(&p);
        } else if entry.metadata().is_ok_and(|m| m.is_dir()) && entry.file_name() != ".git" {
            clean_stale_temps(&p);
        }
    }
}

fn clean_uncommitted_worktree(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == ".git" || name == "local" {
            continue;
        }
        let p = entry.path();
        if entry.metadata().is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir_all(p);
        } else {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn load_commit(git_bin: &Path, repo: &Path, rev: &str) -> Result<Content, String> {
    let tree = run_git(git_cmd(git_bin, repo, &["ls-tree", "-r", "-z", rev]), None)?;
    let mut oids_paths = Vec::new();
    let mut batch_in = Vec::new();
    for entry in tree.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let tab = entry
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed ls-tree entry")?;
        let header = std::str::from_utf8(&entry[..tab]).map_err(|e| e.to_string())?;
        let path = std::str::from_utf8(&entry[tab + 1..])
            .map_err(|e| e.to_string())?
            .to_owned();
        let oid = header
            .split_whitespace()
            .nth(2)
            .ok_or("missing object id in ls-tree")?;
        batch_in.extend_from_slice(oid.as_bytes());
        batch_in.push(b'\n');
        oids_paths.push(path);
    }

    let blobs = run_git(
        git_cmd(git_bin, repo, &["cat-file", "--batch"]),
        Some(&batch_in),
    )?;
    let mut files = Files::new();
    let mut cursor = 0usize;
    for path in oids_paths {
        let nl = blobs[cursor..]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or("truncated cat-file header")?;
        let hdr = std::str::from_utf8(&blobs[cursor..cursor + nl]).map_err(|e| e.to_string())?;
        let size: usize = hdr
            .split_whitespace()
            .nth(2)
            .ok_or("missing blob size")?
            .parse()
            .map_err(|e| format!("bad blob size: {e}"))?;
        cursor += nl + 1;
        let data = blobs[cursor..cursor + size].to_vec();
        cursor += size + 1;
        files.insert(path, data);
    }
    read(&files)
}

fn load_worktree(repo: &Path) -> Result<Content, String> {
    fn collect(root: &Path, cur: &Path, out: &mut Files) -> Result<(), String> {
        let entries = std::fs::read_dir(cur).map_err(|e| format!("readdir: {e}"))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            let meta = entry.metadata().map_err(|e| format!("stat: {e}"))?;
            if meta.is_dir() {
                collect(root, &p, out)?;
            } else if meta.is_file() {
                let rel = p
                    .strip_prefix(root)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = std::fs::read(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
                out.insert(rel, bytes);
            }
        }
        Ok(())
    }
    let mut files = Files::new();
    collect(repo, repo, &mut files)?;
    read(&files)
}
