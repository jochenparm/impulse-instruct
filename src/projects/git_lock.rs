//! Publish the ordinary Git index and loose refs with a recoverable lock.
//! A hard link to our durable payload identifies our lock even after a power loss.
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::git::{Fail, Git};
use super::recovery::{
    atomic_write, file_type, read_regular_limit, rename_new, staging_dir, sync_dir,
};

const REF_RECEIPT: &str = "local/git-publication";
const INDEX_RECEIPT: &str = "local/git-index-publication";

fn paths(dir: &Path, rel: &str) -> Result<(PathBuf, PathBuf), String> {
    let tag = rel
        .strip_prefix("refs/tags/checkpoint/")
        .or_else(|| rel.strip_prefix("refs/tags/checkpoints/"))
        .is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'%'))
        });
    let line = rel
        .strip_prefix("refs/kapellmeister/lines/")
        .is_some_and(|id| id.parse::<u64>().is_ok() && id.bytes().all(|b| b.is_ascii_digit()));
    let observed = rel
        .strip_prefix("refs/kapellmeister/before/")
        .is_some_and(|oid| {
            matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
        });
    if !matches!(rel, "index" | "refs/heads/main") && !tag && !line && !observed {
        return Err("Invalid pending Git publication".into());
    }
    let repo = dir.join(".git");
    let mut dest = repo.clone();
    for component in rel.split('/') {
        if file_type(&dest)?.is_some_and(|t| !t.is_dir()) {
            return Err(format!("Invalid Git directory {}", dest.display()));
        }
        dest.push(component);
    }
    Ok((dest, repo.join(format!("{rel}.lock"))))
}

fn io_fail(e: io::Error) -> Fail {
    Fail::Error(e.to_string())
}

fn owns_lock(payload: &Path, lock: &Path) -> Result<bool, Fail> {
    let source = fs::symlink_metadata(payload).map_err(io_fail)?;
    if !source.is_file() {
        return Err("Invalid Git publication payload".to_owned().into());
    }
    match lock.symlink_metadata() {
        Ok(meta) => Ok(meta.is_file() && source.dev() == meta.dev() && source.ino() == meta.ino()),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ENAMETOOLONG) =>
        {
            Ok(false)
        }
        Err(e) => Err(io_fail(e)),
    }
}

/// Keep proof along with this durable write set if the ref is interrupted
/// after publishing the ordinary index. A later Git client replaces its inode.
pub(super) fn index_was_published(dir: &Path) -> Result<bool, Fail> {
    let proof = dir.join("local/write-set/published-index");
    if file_type(&proof)?.is_none() {
        return Ok(false);
    }
    owns_lock(&proof, &dir.join(".git/index"))
}

pub(super) fn mark_index(dir: &Path) -> Result<(), Fail> {
    let pending = dir.join("local/write-set");
    let proof = pending.join("published-index");
    match fs::remove_file(&proof) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_fail(e)),
    }
    fs::hard_link(dir.join(INDEX_RECEIPT).join("payload"), proof)
        .and_then(|()| sync_dir(&pending))
        .map_err(io_fail)
}

/// Caller holds exclusive access to journal helpers. Other Git clients can keep
/// their own locks: only the inode also named in our private receipt is ours.
pub(super) fn retire(dir: &Path) -> Result<(), Fail> {
    retire_one(dir, INDEX_RECEIPT)?;
    retire_one(dir, REF_RECEIPT)
}

fn retire_one(dir: &Path, name: &str) -> Result<(), Fail> {
    let receipt = dir.join(name);
    match file_type(&receipt)? {
        None => return Ok(()),
        Some(t) if t.is_dir() => {}
        Some(_) => return Err("Invalid Git publication receipt".to_owned().into()),
    }
    let rel = read_regular_limit(&receipt.join("target"), 1024).map_err(io_fail)?;
    let (_, lock) = paths(dir, std::str::from_utf8(&rel).map_err(|e| e.to_string())?)?;
    if owns_lock(&receipt.join("payload"), &lock)? {
        fs::remove_file(&lock).map_err(io_fail)?;
        sync_dir(lock.parent().expect("Git lock parent")).map_err(io_fail)?;
    }
    let local = dir.join("local");
    let retired = staging_dir(&local)?;
    fs::rename(&receipt, &retired)
        .and_then(|()| sync_dir(&local))
        .and_then(|()| fs::remove_dir_all(retired))
        .map_err(io_fail)
}

pub(super) fn publish(
    git: &Git,
    rel: &str,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
    check: impl FnOnce() -> Result<bool, Fail>,
) -> Result<(), Fail> {
    change(git, rel, Change::Publish, prepare, check)
}

enum Change {
    Publish,
    RemoveRedundant,
}

/// main already reaches this step. Only retire its loose alias when we can
/// lock it. Packed refs and another client's lock can safely stay as they are.
pub(super) fn remove_redundant(git: &Git, id: u64, expected: &str) -> Result<(), Fail> {
    let rel = format!("refs/kapellmeister/lines/{id}");
    let (dest, _) = paths(&git.dir, &rel)?;
    if file_type(&dest)?.is_none() {
        return Ok(());
    }
    change(
        git,
        &rel,
        Change::RemoveRedundant,
        |p| fs::write(p, []),
        || match read_regular_limit(&dest, 1024) {
            // Removing a loose override could expose an older packed value.
            Ok(bytes) => Ok(
                bytes.strip_suffix(b"\n").unwrap_or(&bytes) == expected.as_bytes()
                    && !git.is_packed(&rel)?,
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io_fail(e)),
        },
    )
}

fn change(
    git: &Git,
    rel: &str,
    operation: Change,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
    check: impl FnOnce() -> Result<bool, Fail>,
) -> Result<(), Fail> {
    let (dest, lock) = paths(&git.dir, rel)?;
    let local = git.dir.join("local");
    let name = if rel == "index" {
        INDEX_RECEIPT
    } else {
        REF_RECEIPT
    };
    let receipt = git.dir.join(name);
    let idle = git.wait_for_orphans()?;
    retire_one(&git.dir, name)?;
    if lock.file_name().expect("lock filename").len() > libc::NAME_MAX as usize {
        return Err("The checkpoint name is too long for a Git reference lock"
            .to_owned()
            .into());
    }
    let parent = dest.parent().expect("Git file parent");
    let repo = git.dir.join(".git");
    let mut directory = repo.clone();
    for component in parent
        .strip_prefix(&repo)
        .expect("Git ref is inside the repository")
        .components()
    {
        directory.push(component);
        if file_type(&directory)?.is_none() {
            match fs::create_dir(&directory) {
                Ok(()) => sync_dir(directory.parent().expect("Git ref parent")).map_err(io_fail)?,
                Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {}
                Err(why) => return Err(io_fail(why)),
            }
        }
        if !file_type(&directory)?.is_some_and(|kind| kind.is_dir()) {
            return Err(format!("Invalid Git ref directory {}", directory.display()).into());
        }
    }
    if file_type(&dest)?.is_some_and(|t| !t.is_file()) {
        return Err(format!("Invalid Git file {rel}").into());
    }
    if file_type(&lock)?.is_some() {
        if matches!(operation, Change::RemoveRedundant) {
            return Ok(());
        }
        return Err(format!("Git file {} is locked", dest.display()).into());
    }
    let stage = staging_dir(&local)?;
    let payload = stage.join("payload");
    prepare(&payload)
        .and_then(|()| fs::File::open(&payload)?.sync_all())
        .and_then(|()| atomic_write(&stage.join("target"), rel.as_bytes()))
        .map_err(io_fail)?;
    rename_new(&stage, &receipt)?;
    sync_dir(&local).map_err(io_fail)?;
    // Git's lockfile convention excludes external writers before the expected ref is read.
    if let Err(e) = fs::hard_link(receipt.join("payload"), &lock) {
        if e.kind() == io::ErrorKind::AlreadyExists && matches!(operation, Change::RemoveRedundant)
        {
            retire_one(&git.dir, name)?;
            return Ok(());
        }
        return Err(format!("cannot acquire {}: {e}", lock.display()).into());
    }
    drop(idle);
    let result = check();
    let _idle = git.wait_for_orphans()?;
    let result = result.and_then(|install| {
        if !install {
            return Ok(());
        }
        if !owns_lock(&receipt.join("payload"), &lock)? {
            return Err("The Git publication lock changed".to_owned().into());
        }
        match operation {
            Change::Publish => fs::rename(&lock, &dest),
            Change::RemoveRedundant => fs::remove_file(&dest),
        }
        .and_then(|()| sync_dir(parent))
        .map_err(io_fail)
    });
    retire_one(&git.dir, name)?;
    result
}
