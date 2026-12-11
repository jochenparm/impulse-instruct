//! The journal's calls to the system `git`.  Every call is tied to the
//! journal's own repository (`GIT_DIR` and `GIT_WORK_TREE` set, every other
//! inherited variable dropped), carries a synthetic identity, writes no
//! reflog, and is stopped when it outlives its deadline.

use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, bounded};

use super::folder::Files;

/// Minimum system git version required to run plumbing commits.
pub const MIN_GIT_VERSION: (u32, u32) = (2, 36);
/// Written into `.git` last, once a repository the journal made is complete:
/// only a repository carrying it is the journal's own.
pub const MARKER: &str = ".git/kapellmeister-journal";
/// Written before `git init` and removed after [`MARKER`]: a `.git` without
/// the marker is the journal's unfinished one only while this file exists.
pub const INIT_PENDING: &str = "local/git-init";
/// Every call's error output.  A call holds a shared lock on it for as long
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
            Fail::Error(why) | Fail::Stalled(why) => f.write_str(why),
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
    let git = dir.join(".git");
    if git.symlink_metadata().is_ok() {
        if dir.join(MARKER).is_file() {
            return Owner::Journal;
        }
        if dir.join(INIT_PENDING).is_file() {
            return Owner::Unfinished;
        }
        return Owner::Foreign(format!(
            "{} is a git repository the journal did not make",
            dir.display()
        ));
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Owner::Journal,
        Err(e) => return Owner::Foreign(format!("{} cannot be read: {e}", dir.display())),
    };
    if dir.join("kapellmeister.json").is_file() {
        return Owner::Journal;
    }
    match entries.flatten().find(|e| e.file_name() != "local") {
        None => Owner::Journal,
        Some(other) => Owner::Foreign(format!(
            "{} holds {:?}, which the journal did not write",
            dir.display(),
            other.file_name()
        )),
    }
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
    let pipe = child.stdout.take();
    let (tx, out) = bounded(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    let mut stdout = None;
    loop {
        let exited = child
            .try_wait()
            .map_err(|e| Fail::Error(format!("git wait failed: {e}")))?;
        if let Some(status) = exited {
            let bytes = stdout.unwrap_or_else(|| {
                let left = deadline.saturating_duration_since(Instant::now());
                out.recv_timeout(left).unwrap_or_default()
            });
            return Ok(Finished::Exited(status, bytes));
        }
        let timed_out = Instant::now() >= deadline;
        if timed_out || stop() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Finished::Killed { timed_out });
        }
        if stdout.is_none() {
            match out.recv_timeout(SLICE) {
                Ok(bytes) => stdout = Some(bytes),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => stdout = Some(Vec::new()),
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
    cmd.env("LC_ALL", "C")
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
        let errors = std::fs::File::create(&errors_path)
            .map_err(|e| format!("cannot write {}: {e}", errors_path.display()))?;
        // Shared, so it stays with git (and what git starts) and keeps a
        // later recovery waiting until they are gone.
        let _ = errors.try_lock_shared();
        let stdin = if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        cmd.stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::from(errors));
        let mut child = cmd.spawn().map_err(|e| format!("git cannot run ({e})"))?;
        drop(cmd);
        let stop = || self.cancelled.load(Ordering::Acquire) || give_way();
        match finish(&mut child, input, Instant::now() + timeout, &stop)? {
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
                // Reaped: nothing of ours holds git's locks any more.
                clean_stale_locks(&self.dir);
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

    /// Wait, up to the call timeout, until no git that an earlier run left
    /// behind (that run killed while git worked) still runs here.
    pub fn wait_for_orphans(&self) -> Result<(), Fail> {
        let path = self.dir.join(ERRORS);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Fail::Error(format!("cannot open {}: {e}", path.display()))),
        };
        let until = Instant::now() + self.timeout;
        loop {
            if file.try_lock().is_ok() {
                return Ok(());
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
        let out = self.run(&["for-each-ref", "--format=%(objectname)", "refs/heads/main"])?;
        let oid = String::from_utf8_lossy(&out).trim().to_owned();
        if !oid.is_empty() {
            return Ok(Some(oid));
        }
        // git passes over a branch it cannot read: one that is there is not new.
        let packed = std::fs::read_to_string(self.dir.join(".git/packed-refs")).unwrap_or_default();
        if self.dir.join(".git/refs/heads/main").exists() || packed.contains(" refs/heads/main") {
            return Err(Fail::Error(
                "refs/heads/main is there but cannot be read".into(),
            ));
        }
        Ok(None)
    }

    /// Move `refs/heads/main` to `new` only from `old` (`None`: only while
    /// there is no branch yet).  A move that a stopped call made before it
    /// was stopped counts.
    pub fn move_main(&self, new: &str, old: Option<&str>) -> Result<(), Fail> {
        let zero = "0".repeat(new.len());
        let old = old.unwrap_or(&zero);
        match self.run(&["update-ref", "refs/heads/main", new, old]) {
            Ok(_) => Ok(()),
            Err(fail) if self.main().ok().flatten().as_deref() == Some(new) => {
                log::warn!("journal: {fail}, but the branch moved");
                Ok(())
            }
            Err(fail) => Err(fail),
        }
    }

    /// Every file of the commit `oid`.
    pub fn read_tree(&self, oid: &str) -> Result<Files, Fail> {
        let listing = self.run(&["ls-tree", "-r", "-z", oid])?;
        let entries = parse_ls_tree(&listing)?;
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
        write_new(&exclude, updated.as_bytes())?;
    }
    Ok(())
}

/// Remove the locks a killed git leaves behind.  Only while no git of the
/// journal runs: after a kill, or after [`Git::wait_for_orphans`].
pub fn clean_stale_locks(repo: &Path) {
    for rel in [
        ".git/index.lock",
        ".git/HEAD.lock",
        ".git/config.lock",
        ".git/refs/heads/main.lock",
        ".git/packed-refs.lock",
        ".git/gc.pid",
    ] {
        let _ = std::fs::remove_file(repo.join(rel));
    }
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
