//! Values a plugin first reports after its parent history step was already committed.
use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::folder::{Files, is_local};

pub(super) const FILE: &str = "local/history-baseline.json";
pub(super) const REFS: &str = "refs/kapellmeister/before";

#[derive(Serialize, Deserialize)]
struct BeforeImage {
    source: [u8; 32],
    // Only the project files containing a newly observed knob or sound.
    values: BTreeMap<String, Option<String>>,
}

fn tracked(files: &Files) -> impl Iterator<Item = (&String, &Vec<u8>)> {
    files.iter().filter(|(p, _)| !is_local(p))
}

fn digest(files: &Files) -> [u8; 32] {
    let mut hash = Sha256::new();
    for (path, bytes) in tracked(files) {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    hash.finalize().into()
}

pub(super) fn between(
    original: &Files,
    observed: &Files,
    replaces: bool,
) -> Result<Option<Vec<u8>>, String> {
    let mut values = BTreeMap::new();
    for (path, bytes) in tracked(observed) {
        if original.get(path) != Some(bytes) {
            values.insert(path.clone(), Some(STANDARD.encode(bytes)));
        }
    }
    for (path, _) in tracked(original) {
        if !observed.contains_key(path) {
            values.insert(path.clone(), None);
        }
    }
    if values.is_empty() && !replaces {
        return Ok(None);
    }
    serde_json::to_vec(&BeforeImage {
        source: digest(original),
        values,
    })
    .map(Some)
    .map_err(|why| why.to_string())
}

/// Outside changes invalidate the old observation. The folder itself stays authoritative.
pub(super) fn apply(files: &mut Files) -> Result<(), String> {
    let Some(bytes) = files.remove(FILE) else {
        return Ok(());
    };
    let before: BeforeImage = serde_json::from_slice(&bytes).map_err(|why| why.to_string())?;
    if before.source != digest(files) {
        return Ok(());
    }
    for (path, value) in before.values {
        if is_local(&path) || !super::transaction::project_path(&path)? {
            return Err(format!("Invalid before-image path {path}"));
        }
        if let Some(value) = value {
            files.insert(path, STANDARD.decode(value).map_err(|why| why.to_string())?);
        } else {
            files.remove(&path);
        }
    }
    Ok(())
}

/// Recognize a materialized before-image only if the journal's ref vouches for it.
pub(super) fn matches_cursor(
    git: &super::git::Git,
    oid: &str,
    mut tree: Files,
    disk: &Files,
) -> Result<bool, super::git::Fail> {
    if tracked(&tree).eq(tracked(disk)) {
        return Ok(true);
    }
    let Some(local) = disk.get(FILE) else {
        return Ok(false);
    };
    let reference = format!("{REFS}/{oid}");
    let Some(blob) = git.reference(&reference)? else {
        return Ok(false);
    };
    let saved = git.run(&["cat-file", "blob", &blob])?;
    if &saved != local {
        return Ok(false);
    }
    tree.insert(FILE.into(), saved);
    apply(&mut tree)?;
    Ok(tracked(&tree).eq(tracked(disk)))
}

/// A checkpoint or local performance change at this same step keeps the original Git tree.
pub(super) fn retain_at_cursor(previous: &Files, next: &mut Files) -> Result<(), String> {
    if !previous.contains_key(FILE) {
        return Ok(());
    }
    let mut effective = previous.clone();
    apply(&mut effective)?;
    if tracked(&effective).eq(tracked(next)) {
        next.retain(|p, _| is_local(p));
        next.extend(tracked(previous).map(|(p, b)| (p.clone(), b.clone())));
        next.insert(FILE.into(), previous[FILE].clone());
    }
    Ok(())
}
