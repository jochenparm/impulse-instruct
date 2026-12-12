//! The journal's calls to the system `git`.  Every call is tied to the
//! journal's own repository (`GIT_DIR` and `GIT_WORK_TREE` set, every other
//! inherited variable dropped), carries a synthetic identity, writes no
//! reflog, and is stopped when it outlives its deadline.

use std::ffi::OsString;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, bounded};
use rustix::process::{Pid, Signal, kill_process_group};

use super::folder::Files;

/// Minimum system git version required to run plumbing commits.
pub const MIN_GIT_VERSION: (u32, u32) = (2, 36);
/// Written into `.git` last, once a repository the journal made is complete:
/// only a repository carrying it is the journal's own.
pub const MARKER: &str = ".git/kapellmeister-journal";
/// Written before `git init` and removed after [`MARKER`]: a `.git` without
/// the marker is the journal's unfinished one only while this file exists.
pub const INIT_PENDING: &str = "local/git-init";
/// Every call's error output. A call holds an exclusive lock on it for as long
/// as git, or anything git starts, runs, also past a killed app.
const ERRORS: &str = "local/git-errors";
/// The identity of every call; a commit's author is set per commit.
pub const COMMITTER: (&str, &str) = ("Kapellmeister", "journal@kapellmeister.invalid");
/// How often a waiting call looks whether it should stop.
const SLICE: Duration = Duration::from_millis(20);
/// Settings of every call: no hooks, no automatic maintenance, no reflog.
const CONFIG: [&str; 10] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "core.logAllRefUpdates=false",
    "-c",
    "core.fsmonitor=false",
];

/// Why a call to git gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// It refused or could not run; the message says why.
    Error(String),
    /// The configured Git executable has disappeared or lost execute permission.
    Unavailable(String),
    /// It did not answer in time and was stopped.
    Stalled(String),
    /// It was stopped because the journal closes or has other work.
    Stopped,
}

impl From<String> for Fail {
    fn from(why: String) -> Fail {
        Fail::Error(why)
    }
}

impl From<Fail> for String {
    fn from(fail: Fail) -> String {
        fail.to_string()
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Error(why) | Fail::Unavailable(why) | Fail::Stalled(why) => f.write_str(why),
            Fail::Stopped => f.write_str("git was stopped"),
        }
    }
}

/// The whole environment of a call in the repository at `dir` (with `PATH`
/// added): nothing git could take from the user's environment, such as
/// another repository, index, object store, configuration or identity.
pub fn env(dir: &Path) -> Vec<(&'static str, OsString)> {
    vec![
        ("GIT_DIR", dir.join(".git").into()),
        ("GIT_WORK_TREE", dir.into()),
        ("GIT_COMMON_DIR", dir.join(".git").into()),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ("GIT_ATTR_NOSYSTEM", "1".into()),
        ("GIT_TERMINAL_PROMPT", "0".into()),
        ("GIT_AUTHOR_NAME", COMMITTER.0.into()),
        ("GIT_AUTHOR_EMAIL", COMMITTER.1.into()),
        ("GIT_COMMITTER_NAME", COMMITTER.0.into()),
        ("GIT_COMMITTER_EMAIL", COMMITTER.1.into()),
        ("LC_ALL", "C".into()),
    ]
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

/// Whose the folder at `dir` is.
#[derive(Debug, PartialEq, Eq)]
pub enum Owner {
    /// Not there yet, empty but for `local/`, written by the journal without
    /// history, or a repository carrying [`MARKER`].
    Journal,
    /// A repository the journal began and never finished: set aside, then
    /// made anew.
    Unfinished,
    /// Someone else's: the journal leaves it alone.
    Foreign(String),
}

/// Whose the folder at `dir` is (see [`Owner`]).
pub fn owner(dir: &Path) -> Owner {
    inspect_owner(dir).unwrap_or_else(Owner::Foreign)
}

fn inspect_owner(dir: &Path) -> Result<Owner, String> {
    use super::recovery::{file_type, optional_bytes};
    let real_dir = |path: &Path| match file_type(path)? {
        None => Ok(false),
        Some(t) if t.is_dir() => Ok(true),
        Some(_) => Err(format!("{} is not a project directory", path.display())),
    };
    if !real_dir(dir)? {
        return Ok(Owner::Journal);
    }
    real_dir(&dir.join("local"))?;
    let manifest = optional_bytes(&dir.join("kapellmeister.json"))?;
    if let Some(bytes) = &manifest {
        super::folder::validate_manifest(bytes)?;
    }
    let initializing = match optional_bytes(&dir.join(INIT_PENDING))? {
        None => false,
        Some(bytes) if bytes.is_empty() => true,
        Some(_) => {
            return Err(format!(
                "Invalid journal initialization marker in {}",
                dir.display()
            ));
        }
    };
    if real_dir(&dir.join(".git"))? {
        for path in [
            "objects",
            "objects/info",
            "objects/pack",
            "refs",
            "refs/heads",
            "refs/tags",
            "refs/tags/checkpoints",
            "refs/tags/checkpoint",
            "refs/kapellmeister",
            "refs/kapellmeister/lines",
            "info",
        ] {
            real_dir(&dir.join(".git").join(path))?;
        }
        for rel in [
            "HEAD",
            "config",
            "index",
            "packed-refs",
            "refs/heads/main",
            "info/exclude",
        ] {
            let path = dir.join(".git").join(rel);
            if file_type(&path)?.is_some_and(|t| !t.is_file()) {
                return Err(format!("{} is not a regular Git file", path.display()));
            }
        }
        for rel in [
            "commondir",
            "reftable",
            "objects/info/alternates",
            "objects/info/http-alternates",
        ] {
            if file_type(&dir.join(".git").join(rel))?.is_some() {
                return Err(format!("Project Git storage redirects through {rel}"));
            }
        }
        let marker = dir.join(MARKER);
        if let Some(bytes) = optional_bytes(&marker)? {
            if bytes == b"kapellmeister journal\n" {
                return Ok(Owner::Journal);
            }
            return Err(format!("{} is not the journal's marker", marker.display()));
        }
        if initializing {
            return Ok(Owner::Unfinished);
        }
        return Err(format!(
            "{} is a git repository the journal did not make",
            dir.display()
        ));
    }
    if manifest.is_some() || super::transaction::has_staged_manifest(dir)? {
        return Ok(Owner::Journal);
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_name() != "local" {
            return Err(format!(
                "{} holds {:?}, which the journal did not write",
                dir.display(),
                entry.file_name()
            ));
        }
    }
    Ok(Owner::Journal)
}

/// How a started call ended.
enum Finished {
    Exited(ExitStatus, Vec<u8>),
    Killed { timed_out: bool },
}

/// Feed `input`, collect the output and reap `child`, killing it at
/// `deadline` or as soon as `stop` says so.
fn finish(
    child: &mut Child,
    input: Option<Vec<u8>>,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<Finished, Fail> {
    if let (Some(mut stdin), Some(bytes)) = (child.stdin.take(), input) {
        // From a thread of its own: git answers while it still reads.
        std::thread::spawn(move || drop(stdin.write_all(&bytes)));
    }
    let mut pipe = child.stdout.take().expect("git stdout is piped");
    let (tx, out) = bounded(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe.read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(result);
    });
    let mut stdout = None;
    loop {
        // Keep the leader's PID reserved until the pipe closes or its group is killed.
        if stdout.is_some()
            && let Some(status) = child
                .try_wait()
                .map_err(|e| format!("git wait failed: {e}"))?
            && let Some(bytes) = stdout.take()
        {
            return Ok(Finished::Exited(status, bytes?));
        }
        let timed_out = Instant::now() >= deadline;
        if timed_out || stop() {
            match kill_process_group(Pid::from_child(child), Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                Err(e) => return Err(format!("cannot stop the git process group: {e}").into()),
            }
            child.wait().map_err(|e| format!("git wait failed: {e}"))?;
            return Ok(Finished::Killed { timed_out });
        }
        if stdout.is_none() {
            match out.recv_timeout(SLICE) {
                Ok(bytes) => stdout = Some(bytes.map_err(|e| format!("git output: {e}"))),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    stdout = Some(Err("git output reader stopped".to_owned()));
                }
            }
        } else {
            // Its output has ended: git is exiting.
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The version of the git at `bin`, asked with nothing of the environment
/// but `PATH`; given up after `timeout` or once `stop` says so.
pub fn probe(bin: &Path, timeout: Duration, stop: &dyn Fn() -> bool) -> Result<(u32, u32), String> {
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd.process_group(0)
        .env("LC_ALL", "C")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("git cannot run ({e})"))?;
    let text = match finish(&mut child, None, Instant::now() + timeout, stop)? {
        Finished::Exited(status, _) if !status.success() => {
            return Err(format!("git --version exited with {status}"));
        }
        Finished::Exited(_, bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Finished::Killed { .. } => return Err("git --version gave no answer".into()),
    };
    parse_git_version(&text).ok_or_else(|| format!("unrecognized git version: {}", text.trim()))
}

/// The system git, tied to the journal's repository at `dir`.
#[derive(Clone)]
pub struct Git {
    pub bin: PathBuf,
    pub dir: PathBuf,
    /// How long one call may take before it is killed.
    pub timeout: Duration,
    /// Set when the journal closes: the call under way stops.
    pub cancelled: Arc<AtomicBool>,
}

impl Git {
    /// A call of `args` in the repository and nowhere else.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            cmd.env("PATH", path);
        }
        cmd.envs(env(&self.dir))
            .current_dir(&self.dir)
            .args(CONFIG)
            .args(args);
        cmd
    }

    /// Run `args` and return what git wrote.
    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>, Fail> {
        self.call(self.command(args), None, self.timeout, &|| false)
    }

    /// Run `args` with `input` on its standard input.
    pub fn feed(&self, args: &[&str], input: Vec<u8>) -> Result<Vec<u8>, Fail> {
        self.call(self.command(args), Some(input), self.timeout, &|| false)
    }

    /// Run `cmd`, killed after `timeout`, when the journal closes or when
    /// `give_way` says so.
    pub fn call(
        &self,
        mut cmd: Command,
        input: Option<Vec<u8>>,
        timeout: Duration,
        give_way: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, Fail> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Fail::Stopped);
        }
        let what = cmd
            .get_args()
            .nth(CONFIG.len())
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        let errors_path = self.dir.join(ERRORS);
        let errors = self.wait_for_orphans()?;
        errors.set_len(0).map_err(|e| format!("git log: {e}"))?;
        let stdin = if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        let stderr = errors.try_clone().map_err(|e| format!("git log: {e}"))?;
        // SAFETY: only fcntl runs after fork. This child and its helpers retain the flock
        // even when a helper redirects stderr. The parent's descriptor remains close-on-exec.
        unsafe {
            cmd.pre_exec(move || {
                rustix::io::fcntl_setfd(&errors, rustix::io::FdFlags::empty()).map_err(Into::into)
            });
        }
        cmd.process_group(0)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr));
        let mut child = cmd.spawn().map_err(|e| {
            let why = format!("git cannot run ({e})");
            match e.kind() {
                ErrorKind::NotFound | ErrorKind::PermissionDenied => Fail::Unavailable(why),
                _ => Fail::Error(why),
            }
        })?;
        drop(cmd);
        let stop = || self.cancelled.load(Ordering::Acquire) || give_way();
        let result = finish(&mut child, input, Instant::now() + timeout, &stop)?;
        let _idle = self.wait_for_orphans()?;
        match result {
            Finished::Exited(status, stdout) if status.success() => Ok(stdout),
            Finished::Exited(status, _) => {
                let said = std::fs::read(&errors_path).unwrap_or_default();
                let said = String::from_utf8_lossy(&said);
                Err(Fail::Error(format!(
                    "git {what} failed ({status}): {}",
                    said.trim()
                )))
            }
            Finished::Killed { timed_out } => {
                if timed_out {
                    Err(Fail::Stalled(format!(
                        "git {what} gave no answer within {} s and was stopped",
                        timeout.as_secs_f32()
                    )))
                } else {
                    Err(Fail::Stopped)
                }
            }
        }
    }

    fn error_file(&self) -> Result<File, Fail> {
        let path = self.dir.join(ERRORS);
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        if !file.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err(format!("{} is not a regular file", path.display()).into());
        }
        Ok(file)
    }

    /// Keep Git idle during recovery or cleanup, including helpers an earlier app left behind.
    pub fn wait_for_orphans(&self) -> Result<File, Fail> {
        let file = self.error_file()?;
        let until = Instant::now() + self.timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(Fail::Error(format!(
                        "cannot lock git in {}: {e}",
                        self.dir.display()
                    )));
                }
            }
            if self.cancelled.load(Ordering::Acquire) {
                return Err(Fail::Stopped);
            }
            if Instant::now() >= until {
                return Err(Fail::Stalled(format!(
                    "a git left by an earlier run still works in {}",
                    self.dir.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Make a repository of the journal's own in the folder, marked as such
    /// only once it is complete.
    pub fn init(&self) -> Result<(), Fail> {
        let pending = self.dir.join(INIT_PENDING);
        write_new(&pending, b"")?;
        self.run(&["init", "--quiet", "--template=", "-b", "main"])?;
        // Also for a person who runs git here: no reflog keeps who they are.
        self.run(&["config", "core.logAllRefUpdates", "false"])?;
        ensure_exclude(&self.dir)?;
        write_new(&self.dir.join(MARKER), b"kapellmeister journal\n")?;
        std::fs::remove_file(&pending)
            .map_err(|e| Fail::Error(format!("cannot remove {}: {e}", pending.display())))
    }

    /// The commit `refs/heads/main` names; `None` before the first one.
    pub fn main(&self) -> Result<Option<String>, Fail> {
        self.reference("refs/heads/main")
    }

    pub(super) fn reference(&self, reference: &str) -> Result<Option<String>, Fail> {
        let out = self.run(&["for-each-ref", "--format=%(objectname)", reference])?;
        let oid = String::from_utf8_lossy(&out).trim().to_owned();
        if !oid.is_empty() {
            return super::transaction::oid(out).map(Some).map_err(Into::into);
        }
        // git passes over a branch it cannot read: one that is there is not new.
        let packed = super::recovery::optional_bytes(&self.dir.join(".git/packed-refs"))?
            .unwrap_or_default();
        let packed = std::str::from_utf8(&packed).map_err(|e| e.to_string())?;
        if super::recovery::file_type(&self.dir.join(".git").join(reference))?.is_some()
            || packed.lines().any(|line| {
                line.split_once(' ')
                    .is_some_and(|(_, name)| name == reference)
            })
        {
            return Err(Fail::Error(format!(
                "{reference} is there but cannot be read"
            )));
        }
        Ok(None)
    }

    /// Move `refs/heads/main` to `new` only from `old` (`None`: only while
    /// there is no branch yet).  A move that a stopped call made before it
    /// was stopped counts.
    pub fn move_main(&self, new: &str, old: Option<&str>) -> Result<(), Fail> {
        self.move_main_with_index(new, old, None)
    }

    pub(super) fn move_main_with_index(
        &self,
        new: &str,
        old: Option<&str>,
        index: Option<&Path>,
    ) -> Result<(), Fail> {
        self.publish_ref("refs/heads/main", new, old, true, || {
            let Some(index) = index else { return Ok(()) };
            super::git_lock::publish(
                self,
                "index",
                |p| std::fs::rename(index, p),
                || {
                    // Both locks are ours. Preserve another client's index, including
                    // staging on a branch they checked out instead of main.
                    if super::recovery::read_regular_limit(&self.dir.join(".git/HEAD"), 1024)
                        .map_err(|why| why.to_string())?
                        != b"ref: refs/heads/main\n"
                    {
                        return Ok(false);
                    }
                    if super::git_lock::index_was_published(&self.dir)? { return Ok(false); }
                    if super::recovery::file_type(&self.dir.join(".git/index"))?.is_none() {
                        super::git_lock::mark_index(&self.dir)?;
                        return Ok(true);
                    }
                    let changes = match old {
                        Some(base) => self.run(&[
                            "diff-index",
                            "--cached",
                            "--name-only",
                            "--no-renames",
                            "-z",
                            base,
                            "--",
                        ])?,
                        None => self.run(&["ls-files", "--cached", "-z"])?,
                    };
                    if !changes.is_empty() {
                        return Err("Git history is waiting for externally staged changes. The project write is pending in the folder.".to_owned().into());
                    }
                    super::git_lock::mark_index(&self.dir)?;
                    Ok(true)
                },
            )
        })?;
        if self.main()?.as_deref() != Some(new) {
            return Err("Git did not retain the new project head".to_owned().into());
        }
        Ok(())
    }

    fn publish_ref(
        &self,
        reference: &str,
        new: &str,
        old: Option<&str>,
        replay: bool,
        under_ref_lock: impl FnOnce() -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        super::transaction::oid(new.as_bytes().to_vec())?;
        super::git_lock::publish(
            self,
            reference,
            |p| std::fs::write(p, format!("{new}\n")),
            || {
                let current = self.reference(reference)?;
                if replay && current.as_deref() == Some(new) {
                    Ok(false)
                } else if current.as_deref() == old {
                    under_ref_lock()?;
                    Ok(true)
                } else {
                    Err(format!("{reference} already exists or changed during publication").into())
                }
            },
        )
    }

    /// Git reads the opened regular files, even if a pending payload name is replaced.
    pub(super) fn hash_files(&self, files: Vec<File>) -> Result<Vec<u8>, Fail> {
        let names: String = files
            .iter()
            .map(|file| format!("/proc/self/fd/{}\n", file.as_raw_fd()))
            .collect();
        let mut command = self.command(&["hash-object", "-w", "--no-filters", "--stdin-paths"]);
        // SAFETY: the owned descriptors stay live until exec, and only fcntl runs after fork.
        unsafe {
            command.pre_exec(move || {
                for file in &files {
                    rustix::io::fcntl_setfd(file, rustix::io::FdFlags::empty())?;
                }
                Ok(())
            });
        }
        self.call(command, Some(names.into_bytes()), self.timeout, &|| false)
    }

    pub(super) fn contains_commit(&self, tip: &str, commit: &str) -> Result<bool, Fail> {
        Ok(self
            .run(&["rev-list", "--max-count=1", commit, "--not", tip])?
            .is_empty())
    }

    pub(super) fn project_entries(&self, oid: &str) -> Result<Vec<(String, String)>, Fail> {
        let listing = self.run(&["ls-tree", "-r", "-z", oid])?;
        let mut model = Vec::new();
        for (blob, path) in parse_ls_tree(&listing)? {
            if !super::folder::is_local(&path) && super::transaction::project_path(&path)? {
                model.push((blob, path));
            }
        }
        Ok(model)
    }

    /// The project model in a commit, excluding any other files the user tracks.
    pub fn read_tree(&self, oid: &str) -> Result<Files, Fail> {
        let entries = self.project_entries(oid)?;
        let mut batch = Vec::new();
        for (oid, _) in &entries {
            batch.extend_from_slice(oid.as_bytes());
            batch.push(b'\n');
        }
        let blobs = self.feed(&["cat-file", "--batch"], batch)?;
        let paths: Vec<String> = entries.into_iter().map(|(_, path)| path).collect();
        Ok(parse_batch(&blobs, paths)?)
    }
}

/// `(object id, path)` of each entry of `git ls-tree -r -z`.
pub fn parse_ls_tree(listing: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for entry in listing.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let tab = entry
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed ls-tree entry")?;
        let header = std::str::from_utf8(&entry[..tab]).map_err(|e| e.to_string())?;
        let path = std::str::from_utf8(&entry[tab + 1..]).map_err(|e| e.to_string())?;
        let oid = header
            .split_whitespace()
            .nth(2)
            .ok_or("missing object id in ls-tree")?;
        out.push((oid.to_owned(), path.to_owned()));
    }
    Ok(out)
}

/// The files `paths` from `git cat-file --batch` output, in the same order.
pub fn parse_batch(blobs: &[u8], paths: Vec<String>) -> Result<Files, String> {
    let mut files = Files::new();
    let mut cursor = 0usize;
    for path in paths {
        let rest = blobs.get(cursor..).unwrap_or_default();
        let nl = rest
            .iter()
            .position(|&b| b == b'\n')
            .ok_or("truncated cat-file header")?;
        let hdr = std::str::from_utf8(&rest[..nl]).map_err(|e| e.to_string())?;
        let size: usize = hdr
            .split_whitespace()
            .nth(2)
            .ok_or_else(|| format!("no object for {path}: {hdr}"))?
            .parse()
            .map_err(|e| format!("bad blob size: {e}"))?;
        cursor += nl + 1;
        let data = blobs
            .get(cursor..cursor + size)
            .ok_or_else(|| format!("truncated object for {path}"))?;
        files.insert(path, data.to_vec());
        cursor += size + 1;
    }
    Ok(files)
}

/// Write `bytes` to `path` through a temporary file in the same folder.
pub fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    super::recovery::atomic_write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Keep `local/` out of the repository.
pub fn ensure_exclude(repo: &Path) -> Result<(), String> {
    let exclude = repo.join(".git/info/exclude");
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let bytes = super::recovery::optional_bytes(&exclude)?.unwrap_or_default();
    let current = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    if !current
        .lines()
        .any(|l| l.trim() == "local/" || l.trim() == "/local/")
    {
        let mut updated = current;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str("/local/\n");
        write_new(&exclude, updated.as_bytes())?;
    }
    Ok(())
}

/// How many loose objects the repository at `dir` holds.
pub fn loose_objects(dir: &Path) -> u64 {
    let Ok(fans) = std::fs::read_dir(dir.join(".git/objects")) else {
        return 0;
    };
    fans.flatten()
        .filter(|fan| {
            let name = fan.file_name();
            name.len() == 2
                && name
                    .to_string_lossy()
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit())
        })
        .filter_map(|fan| std::fs::read_dir(fan.path()).ok())
        .map(|objects| objects.count() as u64)
        .sum()
}

fn checkpoint_component(name: &str) -> String {
    use std::fmt::Write;
    let mut component = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
            component.push(char::from(byte));
        } else {
            write!(component, "%{byte:02X}").expect("String write");
        }
    }
    component
}

fn checkpoint_name(component: &str) -> Result<String, Fail> {
    let mut out = Vec::new();
    let mut bytes = component.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let digit = |b: Option<u8>| {
                b.and_then(|c| char::from(c).to_digit(16))
                    .ok_or_else(|| Fail::Error("Invalid checkpoint name in Git".into()))
            };
            out.push((16 * digit(bytes.next())? + digit(bytes.next())?) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|why| Fail::Error(why.to_string()))
}

impl Git {
    pub(super) fn store_before_image(&self, parent: &str, bytes: Vec<u8>) -> Result<(), Fail> {
        let reference = format!("{}/{parent}", super::baseline::REFS);
        let old = self.reference(&reference)?;
        let blob = super::transaction::oid(self.feed(&["hash-object", "-w", "--stdin"], bytes)?)?;
        self.publish_ref(&reference, &blob, old.as_deref(), true, || Ok(()))
    }

    pub(super) fn keep_line(&self, id: u64, head: &str) -> Result<(), Fail> {
        self.publish_ref(
            &format!("refs/kapellmeister/lines/{id}"),
            head,
            None,
            true,
            || Ok(()),
        )
    }

    pub(super) fn forget_line(&self, id: u64, expected: &str) -> Result<(), Fail> {
        let reference = format!("refs/kapellmeister/lines/{id}");
        if self.reference(&reference)?.is_some() {
            self.run(&["update-ref", "--no-deref", "-d", &reference, expected])?;
        }
        Ok(())
    }

    pub(super) fn checkpoint(&self, name: &str, head: &str) -> Result<(), Fail> {
        let component = checkpoint_component(name);
        if self
            .reference(&format!("refs/tags/checkpoints/{component}"))?
            .is_some()
        {
            return Err(format!("Checkpoint {name} already exists").into());
        }
        let reference = format!("refs/tags/checkpoint/{component}");
        let tag = format!(
            "object {head}\ntype commit\ntag checkpoint/{component}\ntagger Kapellmeister <journal@kapellmeister.invalid> {} +0000\n\n{name}\n",
            super::recovery::unix_now()
        );
        let oid = super::transaction::oid(self.feed(&["mktag"], tag.into_bytes())?)?;
        self.publish_ref(&reference, &oid, None, false, || Ok(()))
    }

    pub(super) fn checkpoint_targets(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, Fail> {
        let raw = self.run(&[
            "for-each-ref",
            "--format=%(refname:lstrip=3)%09%(objecttype)%09%(objectname)%09%(*objectname)",
            "refs/tags/checkpoint/",
            "refs/tags/checkpoints/",
        ])?;
        let mut points = std::collections::BTreeMap::new();
        for row in std::str::from_utf8(&raw)
            .map_err(|e| e.to_string())?
            .lines()
        {
            let fields: Vec<_> = row.split('\t').collect();
            let (name, target) = match fields.as_slice() {
                [name, "commit", oid, ""] | [name, "tag", _, oid] => (checkpoint_name(name)?, *oid),
                _ => return Err("Invalid project checkpoint".to_owned().into()),
            };
            let oid = super::transaction::oid(target.as_bytes().to_vec())?;
            if points.insert(name, oid).is_some() {
                return Err("Duplicate checkpoint name".to_owned().into());
            }
        }
        Ok(points)
    }

    pub(super) fn checkpoints(&self) -> Result<Vec<String>, Fail> {
        Ok(self.checkpoint_targets()?.into_keys().collect())
    }
}
