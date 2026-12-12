//! Values a plugin first reports after its parent history step was already committed.
use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::folder::{Files, is_local};
use super::git::{Fail, Git};
use crate::model::StripRef;

pub(super) const FILE: &str = "local/history-baseline.json";
pub(super) const REFS: &str = "refs/kapellmeister/before";

#[derive(Serialize, Deserialize)]
struct BeforeImage {
    source: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paths: Option<BTreeMap<String, Source>>,

    // Only the project files containing a newly observed knob or sound.
    values: BTreeMap<String, Option<String>>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Source {
    hash: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin: Option<(StripRef, String)>,
}

// The same state-file name can belong to a different plugin after an outside edit.
fn sources(
    files: &Files,
    values: &BTreeMap<String, Option<String>>,
) -> Result<BTreeMap<String, Source>, String> {
    let mut owners = BTreeMap::new();
    if values.keys().any(|path| path.starts_with("states/")) {
        let project = super::folder::read_project(files)?;
        for (slot, (strip, name, _)) in crate::engine::supervisor::all_slots(&project) {
            owners.insert(super::folder::state_path(slot), (strip, name.to_owned()));
        }
    }
    Ok(values
        .keys()
        .map(|path| {
            let hash = super::working_file::digest(files.get(path).map(Vec::as_slice));
            (
                path.clone(),
                Source {
                    hash,
                    plugin: owners.remove(path),
                },
            )
        })
        .collect())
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
        paths: Some(sources(original, &values)?),
        values,
    })
    .map(Some)
    .map_err(|why| why.to_string())
}

/// Apply each observation only while its source file and plugin still match.
pub(super) fn apply(files: &mut Files) -> Result<(), String> {
    let Some(bytes) = files.remove(FILE) else {
        return Ok(());
    };
    let before: BeforeImage = serde_json::from_slice(&bytes).map_err(|why| why.to_string())?;
    overlay(before, files)
}

fn overlay(before: BeforeImage, files: &mut Files) -> Result<(), String> {
    let current = if before.paths.is_some() {
        sources(files, &before.values)?
    } else if before.source == digest(files) {
        BTreeMap::new()
    } else {
        return Ok(());
    };
    for (path, value) in before.values {
        if is_local(&path) || !super::transaction::project_path(&path)? {
            return Err(format!("Invalid before-image path {path}"));
        }
        if let Some(paths) = &before.paths {
            let source = paths
                .get(&path)
                .ok_or_else(|| format!("Missing before-image source for {path}"))?;
            if current.get(&path) != Some(source) {
                continue;
            }
        }
        if let Some(value) = value {
            files.insert(path, STANDARD.decode(value).map_err(|why| why.to_string())?);
        } else {
            files.remove(&path);
        }
    }
    Ok(())
}

/// Older images recorded one digest for the entire tree. The saved Git blob and
/// its original commit supply the per-file preconditions when that tree changed.
pub(super) fn apply_recovered(
    git: &Git,
    head: Option<&str>,
    files: &mut Files,
) -> Result<(), Fail> {
    let Some(bytes) = files.remove(FILE) else {
        return Ok(());
    };
    let mut before: BeforeImage = serde_json::from_slice(&bytes).map_err(|why| why.to_string())?;
    if before.paths.is_none()
        && before.source != digest(files)
        && let Some(head) = head
        && let Some(blob) = git.reference(&format!("{REFS}/{head}"))?
        && git.run(&["cat-file", "blob", &blob])? == bytes
    {
        let original = git.read_tree(head)?;
        if before.source == digest(&original) {
            before.paths = Some(sources(&original, &before.values)?);
        }
    }
    overlay(before, files).map_err(Into::into)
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
