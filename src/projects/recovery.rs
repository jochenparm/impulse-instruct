//! The journal's folder on disk: its lock, writes that never leave a
//! torn file, and reading it back after a run that was killed, with
//! whatever that run left unfinished put aside first.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::file::Content;
use super::folder::{Files, read};
use super::git::{Fail, Git, INIT_PENDING, Owner, git_supported, owner, probe};
use super::journal::{DEFAULT_GIT_TIMEOUT, parse_commit_message};
use super::transaction::{self, project_path};
use crate::command::{Author, digest::LogEntry};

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
    Failed(Fail),
}

impl From<Halt> for String {
    fn from(halt: Halt) -> String {
        match halt {
            Halt::Foreign(why) => why,
            Halt::Failed(fail) => fail.to_string(),
        }
    }
}

/// Reopen an existing journal folder on disk after an ungraceful exit (`SIGKILL`),
/// locking `local/journal.lock` for the recovery read.
pub fn reopen_repo(dir: &Path) -> Result<Option<Recovered>, String> {
    reopen_repo_with(dir, Path::new("git"))
}

pub fn reopen_repo_with(dir: &Path, git_bin: &Path) -> Result<Option<Recovered>, String> {
    if file_type(dir)?.is_none() {
        return Ok(None);
    }
    if let Owner::Foreign(why) = owner(dir) {
        return Err(why);
    }
    let _lock = try_lock_folder(dir)?;
    let history = probe(git_bin, DEFAULT_GIT_TIMEOUT, &|| false).is_ok_and(git_supported);
    let git = Git {
        bin: git_bin.into(),
        dir: dir.into(),
        timeout: DEFAULT_GIT_TIMEOUT,
        cancelled: Arc::default(),
    };
    Ok(recover(&git, history)?.0)
}

/// Replay an interrupted write, then adopt the validated working folder.
pub(super) fn recover(git: &Git, history: bool) -> Result<(Option<Recovered>, Files), Halt> {
    let dir = &git.dir;
    let ownership = owner(dir);
    if let Owner::Foreign(why) = ownership {
        return Err(Halt::Foreign(why));
    }
    let run = || -> Result<(Option<Recovered>, Files), Fail> {
        let idle = git.wait_for_orphans()?;
        let ownership = owner(dir);
        if let Owner::Foreign(why) = ownership {
            return Err(why.into());
        }
        super::git_lock::retire(dir)?;
        if ownership == Owner::Unfinished {
            set_aside_git(dir)?;
        }
        if file_type(&dir.join(INIT_PENDING))?.is_some() {
            fs::remove_file(dir.join(INIT_PENDING)).map_err(|e| e.to_string())?;
        }
        let existing_git = file_type(&dir.join(".git"))?.is_some();
        drop(idle);
        transaction::resume(git, history)?;
        let mut leftovers = Vec::new();
        let mut disk = project_files(dir, &mut leftovers)?;
        if disk.is_empty() && (!existing_git || !history || git.main()?.is_none()) {
            remove_leftovers(leftovers)?;
            return Ok((None, disk));
        }
        // Validate the working folder before considering its differences from Git.
        let mut content = read(&disk)?;
        let offline = offline_revision(dir)?;
        let mut entry = offline
            .as_ref()
            .map(|o| o.entry.clone())
            .unwrap_or_else(|| LogEntry {
                rev: 0,
                author: Author::User,
                label: "Recovered folder".into(),
                lines: Vec::new(),
            });
        let mut head = None;
        if history {
            let has_git = file_type(&dir.join(".git"))?.is_some();
            if has_git {
                head = git.main()?;
            }
            let mut changed = true;
            if let Some(old) = head.as_deref() {
                let tree = git.read_tree(old)?;
                changed = !super::baseline::matches_cursor(git, old, tree, &disk)?;
                let msg = git.run(&[
                    "log",
                    "-1",
                    "--first-parent",
                    "--format=%B",
                    "--grep=^Revision: [0-9][0-9]*$",
                    old,
                ])?;
                let (label, lines, rev) = parse_commit_message(&String::from_utf8_lossy(&msg))
                    .ok_or_else(|| "The project commit has no revision".to_owned())?;
                if offline.is_none() {
                    entry = LogEntry {
                        rev,
                        author: Author::User,
                        label,
                        lines,
                    };
                }
            }
            if changed || offline.is_some() {
                entry.label = if offline.is_some() || head.is_none() {
                    "History resumed"
                } else {
                    "Edited outside"
                }
                .into();
                entry.rev = entry.rev.saturating_add(1);
                entry.lines = vec![entry.label.clone()];
                // Use the active offline step's ID when that ID is free in the returning history.
                let mut step = offline.as_ref().and_then(|o| o.step);
                if let (Some(id), Some(parent)) = (step, head.as_deref())
                    && super::history::Catalog::read(git, parent)?.oid(id).is_ok()
                {
                    step = None;
                }
                let (new_head, effective, recovered_content) = transaction::record_folder_at(
                    git,
                    &disk,
                    head.as_deref(),
                    &entry,
                    unix_now(),
                    step,
                )?;
                head = Some(new_head);
                disk = effective;
                content = recovered_content;
            }
        }
        remove_leftovers(leftovers)?;
        Ok((
            Some(Recovered {
                content,
                head_oid: head,
                rev: entry.rev,
                label: entry.label,
                lines: entry.lines,
            }),
            disk,
        ))
    };
    run().map_err(Halt::Failed)
}

/// Move an unfinished `.git` into `local/`, out of the way of a new one.
fn set_aside_git(dir: &Path) -> Result<(), String> {
    let local = dir.join("local");
    let stamp = unix_now();
    for suffix in 0u64.. {
        let to = local.join(format!("unfinished-git-{stamp}-{suffix}"));
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            dir.join(".git"),
            rustix::fs::CWD,
            &to,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                log::warn!("journal: an unfinished repository goes to {}", to.display());
                return sync_dir(dir)
                    .and_then(|()| sync_dir(&local))
                    .map_err(|e| e.to_string());
            }
            Err(rustix::io::Errno::EXIST) => continue,
            Err(e) => return Err(format!("cannot set aside .git: {e}")),
        }
    }
    unreachable!()
}

pub(super) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn try_lock_folder(dir: &Path) -> Result<std::fs::File, String> {
    let path = dir.join(LOCK_FILE);
    std::fs::create_dir_all(dir.join("local"))
        .map_err(|e| format!("cannot prepare {}: {e}", path.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("{} is not a regular lock file", path.display()));
    }
    lock_file(file, dir)
}

pub(super) fn lock_file(file: fs::File, dir: &Path) -> Result<fs::File, String> {
    // A process another thread starts holds a copy of every descriptor
    // until it runs its program: a lock just let go may seem held a moment.
    for _ in 0..20 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(format!("cannot lock {}: {e}", dir.display())),
        }
    }
    Err(format!("{} is used by another instance", dir.display()))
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
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&temp, path))
        .and_then(|()| sync_dir(path.parent().expect("project file has a parent")));
    if res.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    res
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

pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

pub(super) fn file_type(path: &Path) -> Result<Option<fs::FileType>, String> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m.file_type())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Open only a regular file. O_NONBLOCK also prevents a substituted FIFO from hanging startup.
pub(super) fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    read_regular_limit(path, u64::MAX)
}

pub(super) fn open_regular(path: &Path) -> io::Result<fs::File> {
    let f = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(f)
}

pub(super) fn read_regular_limit(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let f = open_regular(path)?;
    let mut bytes = Vec::new();
    f.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::other(format!("{} is too large", path.display())));
    }
    Ok(bytes)
}

pub(super) fn optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match read_regular(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub(super) fn checked_file(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if !project_path(rel)? {
        return Err(format!("Unexpected project file {rel}"));
    }
    let mut path = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        if let Some(t) = file_type(&path)?
            && if parts.peek().is_some() {
                !t.is_dir()
            } else {
                !t.is_file()
            }
        {
            return Err(format!("Unexpected file type at {}", path.display()));
        }
    }
    Ok(path)
}

pub(super) fn staging_dir(parent: &Path) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let path = parent.join(format!(
            ".kapellmeister-work-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
}

pub(super) fn rename_new(old: &Path, new: &Path) -> Result<(), String> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, old, CWD, new, RenameFlags::NOREPLACE)
        .map_err(|e| format!("{}: {e}", new.display()))
}

pub(super) fn inspect_folder(dir: &Path) -> Result<(), String> {
    // Take one snapshot of the files across the journal's multi-file install.
    let folder = fs::File::open(dir).map_err(|e| e.to_string())?;
    folder.lock_shared().map_err(|e| e.to_string())?;
    if let Owner::Foreign(why) = owner(dir) {
        return Err(why);
    }
    let files = project_files(dir, &mut Vec::new())?;
    drop(folder);
    read(&files)?;
    offline_revision(dir)?;
    Ok(())
}

fn offline_revision(dir: &Path) -> Result<Option<transaction::Offline>, String> {
    let path = dir.join(transaction::OFFLINE);
    optional_bytes(&path)?
        .map(|bytes| {
            serde_json::from_slice(&bytes).map_err(|why| format!("{}: {why}", path.display()))
        })
        .transpose()
}

pub(super) fn verify_write_set(dir: &Path, tracked: &[String]) -> Result<(), String> {
    let disk = project_files(dir, &mut Vec::new())?;
    if tracked.iter().any(|path| !disk.contains_key(path)) {
        return Err("The recovered project files do not match the pending write".into());
    }
    read(&disk).map(|_| ())
}

fn numbered_temp(name: &str, prefix: &str, suffix: &str) -> bool {
    let decimal = |n: &str| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
    name.strip_prefix(prefix)
        .and_then(|n| n.strip_suffix(suffix))
        .and_then(|n| n.split_once('-'))
        .is_some_and(|(pid, seq)| decimal(pid) && decimal(seq))
}

fn remove_leftovers(entries: Vec<fs::DirEntry>) -> Result<(), String> {
    for entry in entries {
        let path = entry.path();
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        }
        .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    }
    Ok(())
}

fn project_files(dir: &Path, leftovers: &mut Vec<fs::DirEntry>) -> Result<Files, String> {
    fn collect(
        root: &Path,
        cur: &Path,
        out: &mut Files,
        leftovers: &mut Vec<fs::DirEntry>,
    ) -> Result<(), String> {
        for entry in fs::read_dir(cur).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("walking this project")
                .to_str()
                .ok_or("Project file has a non-UTF-8 name")?;
            if rel == ".git" {
                continue;
            }
            if rel == "local" {
                for child in fs::read_dir(&path).map_err(|e| e.to_string())? {
                    let child = child.map_err(|e| e.to_string())?;
                    let kind = child.file_type().map_err(|e| e.to_string())?;
                    let name = child.file_name();
                    let name = name.to_string_lossy();
                    if (kind.is_dir() && numbered_temp(&name, ".kapellmeister-work-", ""))
                        || (kind.is_file() && numbered_temp(&name, ".kapellmeister-", ".tmp"))
                    {
                        leftovers.push(child);
                    }
                }
                for local in ["local/performance.json", super::baseline::FILE] {
                    if let Some(bytes) = optional_bytes(&checked_file(root, local)?)? {
                        out.insert(local.to_owned(), bytes);
                    }
                }
                continue;
            }
            let t = entry.file_type().map_err(|e| e.to_string())?;
            if t.is_symlink() {
                return Err(format!("Project contains a symbolic link at {rel}"));
            }
            if t.is_dir() && (rel == "tracks" || rel == "states" || rel.starts_with("tracks/")) {
                collect(root, &path, out, leftovers)?;
            } else if t.is_file()
                && numbered_temp(
                    &entry.file_name().to_string_lossy(),
                    ".kapellmeister-",
                    ".tmp",
                )
            {
                leftovers.push(entry);
            } else if project_path(rel)? {
                out.insert(
                    rel.to_owned(),
                    read_regular(&path).map_err(|e| e.to_string())?,
                );
            }
        }
        Ok(())
    }
    let mut files = Files::new();
    collect(dir, dir, &mut files, leftovers)?;
    Ok(files)
}

pub(super) fn duplicate_folder(from: &Path, to: &Path, model: &Files) -> Result<(), String> {
    fn copy_tree(from: &Path, to: &Path, rel: &Path) -> io::Result<()> {
        for entry in fs::read_dir(from.join(rel))? {
            let entry = entry?;
            let next = rel.join(entry.file_name());
            let name = next
                .to_str()
                .ok_or_else(|| io::Error::other("Invalid project filename"))?;
            // The stage already holds the captured model. Only history and unrelated files come from disk.
            if next.starts_with("local")
                || next == Path::new(".git/index")
                || (next.starts_with(".git") && name.ends_with(".lock"))
                || project_path(name).unwrap_or(true)
            {
                continue;
            }
            let ty = entry.file_type()?;
            if ty.is_dir() {
                fs::create_dir_all(to.join(&next))?;
                copy_tree(from, to, &next)?;
            } else if to.join(&next).is_dir() || matches!(name, "tracks" | "states") {
                continue;
            } else if ty.is_file() {
                let target = to.join(&next);
                let mut src = open_regular(&entry.path())?;
                let mut dst = fs::File::create_new(target)?;
                io::copy(&mut src, &mut dst)?;
                dst.set_permissions(src.metadata()?.permissions())?;
                dst.sync_all()?;
            } else {
                return Err(io::Error::other(format!(
                    "Cannot duplicate {}",
                    entry.path().display()
                )));
            }
        }
        sync_dir(&to.join(rel))
    }
    for (rel, bytes) in model {
        let path = checked_file(to, rel)?;
        transaction::create_parent(path.parent().expect("project file has a parent"))
            .map_err(|why| why.to_string())?;
        atomic_write(&path, bytes).map_err(|why| why.to_string())?;
    }
    fs::create_dir_all(to.join("local")).map_err(|why| why.to_string())?;
    copy_tree(from, to, Path::new("")).map_err(|why| why.to_string())
}

#[cfg(test)]
#[test]
fn duplicating_a_rescued_track_requires_syncing_its_parent_directory() {
    use std::os::unix::fs::PermissionsExt;

    let root = staging_dir(&std::env::temp_dir()).unwrap();
    let source = root.join("source");
    let copy = root.join("copy");
    let tracks = copy.join("tracks");
    fs::create_dir(&source).unwrap();
    fs::create_dir_all(&tracks).unwrap();
    // Creating tracks/0 needs write and search access. Syncing tracks also needs read access.
    let permissions = fs::metadata(&tracks).unwrap().permissions();
    fs::set_permissions(&tracks, fs::Permissions::from_mode(0o300)).unwrap();
    let can_sync = fs::File::open(&tracks).is_ok();
    let files = Files::from([("tracks/0/track.json".into(), b"{}".to_vec())]);
    let result = duplicate_folder(&source, &copy, &files);
    fs::set_permissions(&tracks, permissions).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert_eq!(result.is_ok(), can_sync, "{result:?}");
}
