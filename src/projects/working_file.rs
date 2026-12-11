//! Update visible files without unlinking an external save that won the race.
use std::fs;
use std::path::Path;

use rustix::fs::{CWD, RenameFlags, renameat_with};
use sha2::{Digest, Sha256};

use super::recovery::{atomic_write, file_type, optional_bytes, rename_new, sync_dir};

pub(super) fn digest(bytes: Option<&[u8]>) -> Option<[u8; 32]> {
    bytes.map(|b| Sha256::digest(b).into())
}

fn sync_move(path: &Path, held: &Path) -> Result<(), String> {
    for entry in [path, held] {
        sync_dir(entry.parent().expect("project file has a parent"))
            .map_err(|why| why.to_string())?;
    }
    Ok(())
}

fn exchange(path: &Path, held: &Path) -> Result<(), String> {
    renameat_with(CWD, path, CWD, held, RenameFlags::EXCHANGE)
        .map_err(|why| format!("Cannot exchange {}: {why}", path.display()))
}

/// After an interrupted exchange, the private name may hold somebody else's bytes.
pub(super) fn check_displaced(
    path: &Path,
    held: &Path,
    desired: Option<&[u8]>,
    before: Option<[u8; 32]>,
) -> Result<(), String> {
    if file_type(held)?.is_none() {
        return Ok(());
    }
    if let Ok(Some(bytes)) = optional_bytes(held)
        && (Some(bytes.as_slice()) == desired || digest(Some(&bytes)) == before)
    {
        return Ok(());
    }
    if optional_bytes(path).is_ok_and(|bytes| bytes.as_deref() == desired) {
        if desired.is_some() {
            exchange(path, held)?;
        } else {
            rename_new(held, path)?;
        }
        sync_move(path, held)?;
    }
    // A competing third save may own the visible name. Retain the displaced inode as well.
    Err(format!(
        "An external save changed {} during publication. Inspect the working file and its pending backup at {}.",
        path.display(),
        held.display()
    ))
}

pub(super) fn install(
    path: &Path,
    held: &Path,
    desired: Option<&[u8]>,
    before: Option<[u8; 32]>,
) -> Result<(), String> {
    check_displaced(path, held, desired, before)?;
    if let Some(bytes) = desired {
        atomic_write(held, bytes).map_err(|why| why.to_string())?;
        if before.is_some() {
            exchange(path, held)?;
        } else {
            rename_new(held, path)?;
        }
    } else {
        if file_type(held)?.is_some() {
            fs::remove_file(held).map_err(|why| why.to_string())?;
        }
        rename_new(path, held)?;
    }
    sync_move(path, held)?;
    check_displaced(path, held, desired, before)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_saves_survive_replacement_deletion_and_interrupted_exchange() {
        let dir = super::super::recovery::staging_dir(&std::env::temp_dir()).unwrap();
        let path = dir.join("brief.md");
        let held = dir.join("displaced");
        for desired in [Some(b"app".as_slice()), None] {
            fs::write(&path, "outside").unwrap();
            assert!(install(&path, &held, desired, digest(Some(b"before"))).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"outside");
            if held.exists() {
                fs::remove_file(&held).unwrap();
            }
            fs::write(&held, "another outside save").unwrap();
            match desired {
                Some(bytes) => fs::write(&path, bytes).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
            assert!(check_displaced(&path, &held, desired, digest(Some(b"before"))).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"another outside save");
            if held.exists() {
                fs::remove_file(&held).unwrap();
            }
        }
        assert!(install(&path, &held, Some(b"new"), None).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"another outside save");
        fs::write(&held, "first outside save").unwrap();
        fs::write(&path, "second outside save").unwrap();
        assert!(check_displaced(&path, &held, Some(b"app"), digest(Some(b"before"))).is_err());
        assert_eq!(fs::read(&held).unwrap(), b"first outside save");
        assert_eq!(fs::read(&path).unwrap(), b"second outside save");
        fs::remove_dir_all(dir).unwrap();
    }
}
