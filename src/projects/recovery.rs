//! The journal's folder on disk: its lock, writes that never leave a
//! torn file, and reading it back after a run that was killed, with
//! whatever that run left unfinished put aside first.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::file::Content;
use super::folder::{Files, is_local, read};
use super::git::{
    Fail, Git, INIT_PENDING, Owner, clean_stale_locks, ensure_exclude, git_supported, owner, probe,
};
use super::journal::{DEFAULT_GIT_TIMEOUT, parse_commit_message};

const LOCK_FILE: &str = "local/journal.lock";

/// Recovered folder state when reopening an existing journal folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub content: Content,
    pub head_oid: Option<String>,
    pub rev: u64,
    pub label: String,
    pub lines: Vec<String>,
}

/// Why a folder was not read back.
pub(super) enum Halt {
    /// It is not the journal's: nothing is written there.
    Foreign(String),
    /// Reading it failed: nothing is written until it succeeds.
    Failed(String),
}

impl From<Halt> for String {
    fn from(halt: Halt) -> String {
        match halt {
            Halt::Foreign(why) | Halt::Failed(why) => why,
        }
    }
}

/// Reopen an existing journal folder on disk after an ungraceful exit (`SIGKILL`),
/// locking `local/journal.lock` for the recovery read.
pub fn reopen_repo(dir: &Path) -> Result<Option<Recovered>, String> {
    reopen_repo_with(dir, Path::new("git"))
}

pub fn reopen_repo_with(dir: &Path, git_bin: &Path) -> Result<Option<Recovered>, String> {
    if let Owner::Foreign(why) = owner(dir) {
        return Err(why);
    }
    let _lock = try_lock_folder(dir)
        .ok_or_else(|| format!("{} is locked by a running instance", dir.display()))?;
    let history = probe(git_bin, DEFAULT_GIT_TIMEOUT, &|| false).is_ok_and(git_supported);
    let git = Git {
        bin: git_bin.into(),
        dir: dir.into(),
        timeout: DEFAULT_GIT_TIMEOUT,
        cancelled: Arc::default(),
    };
    Ok(recover(&git, history)?)
}

/// Read the folder back as its last commit holds it (or, without history,
/// as its files are), after putting aside what a killed run left unfinished.
pub(super) fn recover(git: &Git, history: bool) -> Result<Option<Recovered>, Halt> {
    let dir = &git.dir;
    if !dir.exists() {
        return Ok(None);
    }
    match owner(dir) {
        Owner::Foreign(why) => return Err(Halt::Foreign(why)),
        Owner::Unfinished => set_aside_git(dir).map_err(Halt::Failed)?,
        Owner::Journal => {}
    }
    let _ = std::fs::remove_file(dir.join(INIT_PENDING));
    clean_stale_temps(dir);
    if history && dir.join(".git").exists() {
        let failed = |fail: Fail| Halt::Failed(fail.to_string());
        git.wait_for_orphans().map_err(failed)?;
        clean_stale_locks(dir);
        let Some(head) = git.main().map_err(failed)? else {
            // Made, never committed to: nothing there was ever kept.
            let _ = std::fs::remove_file(dir.join(".git/index"));
            clean_uncommitted_worktree(dir);
            return Ok(None);
        };
        ensure_exclude(dir).map_err(Halt::Failed)?;
        git.run(&["reset", "--hard", "--quiet", &head])
            .map_err(failed)?;
        git.run(&["clean", "-fdq", "-e", "/local"])
            .map_err(failed)?;
        let msg_raw = git
            .run(&["log", "-1", "--format=%B", &head])
            .map_err(failed)?;
        let msg = String::from_utf8_lossy(&msg_raw);
        let (label, lines, rev) = parse_commit_message(&msg).unwrap_or_else(|| {
            (
                msg.lines().next().unwrap_or("Recovered").to_owned(),
                Vec::new(),
                0,
            )
        });
        let files = git.read_tree(&head).map_err(failed)?;
        let content = read(&files).map_err(Halt::Failed)?;
        return Ok(Some(Recovered {
            content,
            head_oid: Some(head),
            rev,
            label,
            lines,
        }));
    }
    if dir.join("kapellmeister.json").exists() {
        let content = load_worktree(dir).map_err(Halt::Failed)?;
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

/// Move an unfinished `.git` into `local/`, out of the way of a new one.
fn set_aside_git(dir: &Path) -> Result<(), String> {
    let to = dir.join(format!("local/unfinished-git-{}", unix_now()));
    log::warn!("journal: an unfinished repository goes to {}", to.display());
    std::fs::rename(dir.join(".git"), &to).map_err(|e| format!("cannot set aside .git: {e}"))
}

pub(super) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn try_lock_folder(dir: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir.join("local")).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .ok()?;
    // A process another thread starts holds a copy of every descriptor
    // until it runs its program: a lock just let go may seem held a moment.
    for _ in 0..20 {
        if file.try_lock().is_ok() {
            return Some(file);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// Write `bytes` to `path` through a temporary file beside it.
pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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

pub(super) fn write_local_files(dir: &Path, prev: &Files, next: &Files) -> Result<(), String> {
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

pub(super) fn prune_empty_parents(root: &Path, file: &Path) {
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
