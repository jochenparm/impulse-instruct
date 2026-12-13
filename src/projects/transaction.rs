//! A project write is recoverable before any of its visible files change.
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use super::working_file;
use serde::{Deserialize, Serialize};

use super::folder::{Files, is_local};
use super::git::{Fail, Git};
use super::journal::{author_identity, commit_message};
use super::recovery::{
    atomic_write, checked_file, file_type, optional_bytes, prune_empty_parents, read_regular,
    rename_new, staging_dir, sync_dir,
};
use crate::command::digest::LogEntry;

const PENDING: &str = "local/write-set";
pub(super) const OFFLINE: &str = "local/offline-revision.json";

pub(super) fn has_pending(dir: &Path) -> Result<bool, String> {
    Ok(file_type(&dir.join(PENDING))?.is_some())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum StepWrite {
    Land {
        id: u64,
        parent: Option<u64>,
    },
    Local,
    Learned {
        id: u64,
    },
    Move {
        id: u64,
        target: String,
        keep: Option<u64>,
        choices: std::collections::BTreeMap<u64, u64>,
    },
}

#[derive(Serialize, Deserialize)]
struct Intent {
    format: u8,
    history: bool,
    parent: Option<String>,
    entry: LogEntry,
    timestamp: u64,
    writes: Vec<String>,
    removes: Vec<String>,
    tracked: Vec<String>,
    full_index: bool,
    #[serde(default)]
    step: Option<StepWrite>,
    #[serde(default)]
    before: Option<Vec<Option<[u8; 32]>>>,
}

impl Intent {
    fn from_files(
        prev: &Files,
        next: &Files,
        parent: Option<&str>,
        entry: &LogEntry,
        timestamp: u64,
        history: bool,
        full_index: bool,
    ) -> Self {
        let writes: Vec<_> = next
            .keys()
            .filter(|p| prev.get(*p) != next.get(*p))
            .cloned()
            .collect();
        let removes: Vec<_> = prev
            .keys()
            .filter(|p| !next.contains_key(*p))
            .cloned()
            .collect();
        let before = writes
            .iter()
            .chain(&removes)
            .map(|p| working_file::digest(prev.get(p).map(Vec::as_slice)))
            .collect();
        Self {
            format: 3,
            step: None,
            history,
            parent: parent.map(str::to_owned),
            entry: entry.clone(),
            timestamp,
            writes,
            removes,
            before: Some(before),
            tracked: next.keys().filter(|p| !is_local(p)).cloned().collect(),
            full_index: full_index || parent.is_none(),
        }
    }

    /// Numbered payloads start with the visible writes. Full snapshots also freeze unchanged blobs.
    fn payloads(&self) -> Vec<&String> {
        let mut paths: Vec<_> = self.writes.iter().collect();
        if self.full_index {
            paths.extend(
                self.tracked
                    .iter()
                    .filter(|p| self.writes.binary_search(p).is_err()),
            );
        }
        paths
    }

    fn validate(&self) -> Result<(), String> {
        let valid_preimages = match (self.format, &self.before) {
            (1, None) => true,
            (2..=4, Some(before)) => before.len() == self.writes.len() + self.removes.len(),
            _ => false,
        };
        if let Some(StepWrite::Move { target, .. }) = &self.step {
            oid(target.as_bytes().to_vec())?;
            if self.parent.is_none() {
                return Err("Missing source for a history move".to_owned());
            }
        }
        if (matches!(
            self.step,
            Some(StepWrite::Local | StepWrite::Learned { .. })
        ) && self.parent.is_none())
            || (matches!(self.step, Some(StepWrite::Local))
                && self
                    .writes
                    .iter()
                    .chain(&self.removes)
                    .any(|p| !is_local(p)))
        {
            return Err("Invalid local history update".into());
        }
        if !valid_preimages
            || self.parent.as_ref().is_some_and(|s| {
                !(s.len() == 40 || s.len() == 64) || !s.bytes().all(|c| c.is_ascii_hexdigit())
            })
            || [&self.writes, &self.removes, &self.tracked]
                .iter()
                .any(|paths| paths.windows(2).any(|pair| pair[0] >= pair[1]))
            || self
                .writes
                .iter()
                .any(|p| self.removes.binary_search(p).is_ok())
            || self.tracked.iter().any(|p| is_local(p))
            || !self.tracked.iter().any(|p| p == "kapellmeister.json")
        {
            return Err("Invalid project write set".into());
        }
        for path in self.writes.iter().chain(&self.removes).chain(&self.tracked) {
            if !project_path(path)? {
                return Err(format!("Invalid write-set path {path}"));
            }
        }
        Ok(())
    }
}

pub(super) fn project_path(path: &str) -> Result<bool, String> {
    use super::folder::file_id;
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["kapellmeister.json" | "project.json" | "scenes.json" | "brief.md"]
        | ["local", "performance.json" | "history-baseline.json"] => {}
        ["tracks", id, "track.json"] => {
            file_id(id, path)?;
        }
        ["tracks", id, "clips", file] if let Some(clip) = file.strip_suffix(".clip") => {
            file_id(id, path)?;
            file_id(clip, path)?;
        }
        ["states", state] => {
            let Some(number) = state.strip_suffix(".state").and_then(|s| {
                s.strip_prefix("instrument-")
                    .or_else(|| s.strip_prefix("insert-"))
            }) else {
                return Ok(false);
            };
            file_id(number, path)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn write(
    git: &Git,
    history: bool,
    prev: &Files,
    next: &Files,
    parent: Option<&str>,
    entry: &LogEntry,
    timestamp: u64,
) -> Result<Option<String>, Fail> {
    let intent = Intent::from_files(
        prev,
        next,
        parent,
        entry,
        timestamp,
        history,
        history && prev.contains_key(super::baseline::FILE),
    );
    publish(git, &intent, next)
}

pub(super) fn write_step(
    git: &Git,
    prev: &Files,
    next: &Files,
    parent: Option<&str>,
    entry: &LogEntry,
    timestamp: u64,
    step: StepWrite,
) -> Result<Option<String>, Fail> {
    // A learned value may already be visible in the folder but absent from the parent commit.
    let full_index =
        matches!(step, StepWrite::Land { .. }) && prev.contains_key(super::baseline::FILE);
    let mut intent = Intent::from_files(prev, next, parent, entry, timestamp, true, full_index);
    intent.format = 4;
    intent.step = Some(step);
    publish(git, &intent, next)
}

pub(super) fn write_offline(
    git: &Git,
    prev: &Files,
    next: &Files,
    entry: &LogEntry,
    timestamp: u64,
    id: u64,
) -> Result<(), Fail> {
    let mut intent = Intent::from_files(prev, next, None, entry, timestamp, false, false);
    intent.format = 4;
    intent.step = Some(StepWrite::Land { id, parent: None });
    publish(git, &intent, next)?;
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Offline {
    #[serde(flatten)]
    pub entry: LogEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
}

fn publish(git: &Git, intent: &Intent, next: &Files) -> Result<Option<String>, Fail> {
    let pending = prepare_intent(git, intent, next)?;
    finish(git, intent.history, &pending, intent, false)
}

/// A new folder can be opened as soon as its files are durable. The writer
/// resumes this same write set on first Open, including after a crash.
pub(super) fn stage_first(git: &Git, files: &Files, entry: &LogEntry) -> Result<(), Fail> {
    let mut intent = Intent::from_files(
        &Files::new(),
        files,
        None,
        entry,
        super::recovery::unix_now(),
        true,
        true,
    );
    intent.format = 4;
    intent.step = Some(StepWrite::Land {
        id: 0,
        parent: None,
    });
    let pending = prepare_intent(git, &intent, files)?;
    apply_files(git, &pending, &intent, false, false)
}

fn prepare_intent(git: &Git, intent: &Intent, next: &Files) -> Result<std::path::PathBuf, Fail> {
    let pending = git.dir.join(PENDING);
    intent.validate()?;
    let stage = staging_dir(&git.dir.join("local"))?;
    let prepare = || -> Result<(), String> {
        for (i, p) in intent.payloads().into_iter().enumerate() {
            atomic_write(&stage.join(i.to_string()), &next[p]).map_err(|e| e.to_string())?;
        }
        let bytes = serde_json::to_vec(intent).map_err(|e| e.to_string())?;
        atomic_write(&stage.join("intent.json"), &bytes).map_err(|e| e.to_string())?;
        rename_new(&stage, &pending)?;
        sync_dir(&git.dir.join("local")).map_err(|e| e.to_string())
    };
    if let Err(e) = prepare() {
        let _ = fs::remove_dir_all(stage);
        return Err(e.into());
    }
    Ok(pending)
}

fn pending_intent(dir: &Path) -> Result<Option<Intent>, String> {
    let pending = dir.join(PENDING);
    match file_type(&pending)? {
        None => return Ok(None),
        Some(t) if t.is_dir() => {}
        _ => return Err("Invalid project write-set folder".to_owned()),
    }
    let bytes = read_regular(&pending.join("intent.json")).map_err(|e| e.to_string())?;
    let intent: Intent = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    intent.validate()?;
    Ok(Some(intent))
}

/// A first write may be interrupted before its manifest reaches the working folder.
pub(super) fn has_staged_manifest(dir: &Path) -> Result<bool, String> {
    let Some(intent) = pending_intent(dir)? else {
        return Ok(false);
    };
    let Some(index) = intent.writes.iter().position(|p| p == "kapellmeister.json") else {
        return Ok(false);
    };
    let bytes =
        read_regular(&dir.join(PENDING).join(index.to_string())).map_err(|e| e.to_string())?;
    super::folder::validate_manifest(&bytes)?;
    Ok(true)
}

pub(super) fn resume(git: &Git, history: bool) -> Result<(), Fail> {
    if let Some(intent) = pending_intent(&git.dir)? {
        // An offline write precedes the full "History resumed" snapshot, even if Git returned.
        finish(
            git,
            history && intent.history,
            &git.dir.join(PENDING),
            &intent,
            true,
        )?;
    }
    Ok(())
}

// A prepared commit can already be on main when the process loses its last acknowledgement.
fn reconcile_tip(git: &Git, pending: &Path, intent: &Intent, tip: &str) -> Result<bool, Fail> {
    if let Some(prepared) = optional_bytes(&pending.join("commit"))? {
        let prepared = oid(prepared)?;
        if prepared == tip || git.contains_commit(tip, &prepared)? {
            return Ok(true);
        }
    }
    let base = intent
        .parent
        .as_deref()
        .ok_or("Another commit created the project branch".to_owned())?;
    if !git.contains_commit(tip, base)? {
        return Err(
            "The project's Git branch no longer descends from the pending edit"
                .to_owned()
                .into(),
        );
    }
    let changes = git.run(&[
        "diff-tree",
        "-r",
        "--no-renames",
        "--name-only",
        "-z",
        base,
        tip,
        "--",
    ])?;
    for path in changes.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = std::str::from_utf8(path).map_err(|e| e.to_string())?;
        if (intent.full_index && project_path(path)?)
            || intent
                .writes
                .iter()
                .chain(&intent.removes)
                .any(|p| p == path)
        {
            return Err(format!("External Git changes overlap the pending edit at {path}").into());
        }
    }
    Ok(false)
}

fn apply_files(
    git: &Git,
    pending: &Path,
    intent: &Intent,
    history: bool,
    recorded: bool,
) -> Result<(), Fail> {
    let legacy_base =
        if history && intent.format == 1 && file_type(&git.dir.join(".git"))?.is_some() {
            intent
                .parent
                .as_deref()
                .map(|base| git.read_tree(base))
                .transpose()?
        } else {
            None
        };
    let mut changes = Vec::new();
    for (i, rel) in intent.writes.iter().chain(&intent.removes).enumerate() {
        let held = pending.join(format!("displaced-{i}"));
        if recorded && file_type(&held)?.is_none() {
            continue;
        }
        let path = checked_file(&git.dir, rel)?;
        let desired = if i < intent.writes.len() {
            Some(read_regular(&pending.join(i.to_string())).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let known_before = match (&intent.before, &legacy_base) {
            (Some(before), _) => Some(before[i]),
            (None, Some(base)) if !is_local(rel) => {
                Some(working_file::digest(base.get(rel).map(Vec::as_slice)))
            }
            _ if intent.parent.is_none() => Some(None),
            _ => None,
        };
        working_file::check_displaced(&path, &held, desired.as_deref(), known_before.flatten())?;
        if recorded {
            continue;
        }
        let current = optional_bytes(&path)?;
        if current == desired {
            continue;
        }
        let before = known_before.ok_or_else(|| {
            format!("Cannot prove the original contents of {rel} for this pending project edit")
        })?;
        if working_file::digest(current.as_deref()) != before {
            return Err(
                format!("External working changes overlap the pending edit at {rel}").into(),
            );
        }
        changes.push((path, held, desired, before));
    }
    if changes.is_empty() {
        return Ok(());
    }
    // Exclude folder inspection only during installation, never while running Git.
    let folder = fs::File::open(&git.dir).map_err(|e| e.to_string())?;
    folder.lock().map_err(|e| e.to_string())?;
    for (path, held, desired, before) in changes {
        if desired.is_some() {
            create_parent(path.parent().expect("project file has a parent"))
                .map_err(|e| e.to_string())?;
        }
        working_file::install(&path, &held, desired.as_deref(), before)?;
        if desired.is_none() {
            prune_empty_parents(&git.dir, &path);
        }
    }
    Ok(())
}

fn finish(
    git: &Git,
    history: bool,
    pending: &Path,
    intent: &Intent,
    replay: bool,
) -> Result<Option<String>, Fail> {
    let parent = if history && file_type(&git.dir.join(".git"))?.is_some() {
        git.main()?
    } else {
        intent.parent.clone()
    };
    let changed = parent != intent.parent;
    let recorded = if changed {
        let tip = parent
            .as_deref()
            .ok_or("The project's Git branch was removed".to_owned())?;
        if let Some(StepWrite::Move { target, .. }) = &intent.step {
            if target != tip {
                return Err("The project branch changed during a history move"
                    .to_owned()
                    .into());
            }
            true
        } else {
            reconcile_tip(git, pending, intent, tip)?
        }
    } else {
        false
    };
    apply_files(git, pending, intent, history, recorded)?;
    if replay {
        let required: &[String] = match (recorded, intent.full_index) {
            (true, _) => &[],
            (false, true) => &intent.tracked,
            (false, false) => &intent.writes,
        };
        super::recovery::verify_write_set(&git.dir, required)?;
    }
    let offline = git.dir.join(OFFLINE);
    let head = if history {
        if file_type(&git.dir.join(".git"))?.is_none() {
            git.init()?;
        }
        let head = if let Some(StepWrite::Move {
            id,
            target,
            keep,
            choices,
        }) = &intent.step
        {
            let from = intent.parent.as_deref().expect("validated move source");
            if let Some(leaf) = keep {
                git.keep_line(*leaf, from)?;
            }
            if !recorded {
                let stage = staging_dir(&git.dir.join("local"))?;
                let index = stage.join("index");
                let mut cmd = git.command(&["read-tree", target]);
                cmd.env("GIT_INDEX_FILE", &index);
                git.call(cmd, None, git.timeout, &|| false)?;
                git.move_main_with_index(target, Some(from), Some(&index))?;
                fs::remove_dir_all(stage).map_err(|why| why.to_string())?;
            }
            atomic_write(
                &git.dir.join(super::history::CHOICES),
                &serde_json::to_vec(choices).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            super::git_lock::remove_redundant(git, *id, target)?;
            target.clone()
        } else if let Some(StepWrite::Learned { .. }) = intent.step {
            let from = intent
                .parent
                .as_deref()
                .ok_or("Missing before-image parent".to_owned())?;
            if git.main()?.as_deref() != Some(from) {
                return Err("The observed step changed".to_owned().into());
            }
            let bytes = read_regular(&git.dir.join(super::baseline::FILE))
                .map_err(|why| why.to_string())?;
            git.store_before_image(from, bytes)?;
            from.to_owned()
        } else if matches!(intent.step, Some(StepWrite::Local)) {
            parent.clone().expect("local update has a parent")
        } else if recorded {
            parent.clone().expect("observed project commit")
        } else {
            commit_files(git, intent, parent.as_deref())?
        };
        if let Some(StepWrite::Land {
            parent: Some(id), ..
        }) = &intent.step
            && let Some(base) = &intent.parent
        {
            super::git_lock::remove_redundant(git, *id, base)?;
        }
        remove_if_present(&offline)?;
        Some(head)
    } else {
        let step = match intent.step {
            Some(
                StepWrite::Land { id, .. } | StepWrite::Move { id, .. } | StepWrite::Learned { id },
            ) => Some(id),
            _ => None,
        };
        let bytes = serde_json::to_vec(&Offline {
            entry: intent.entry.clone(),
            step,
        })
        .map_err(|e| e.to_string())?;
        atomic_write(&offline, &bytes).map_err(|e| e.to_string())?;
        None
    };
    // A writer may have kept an old inode open until the Git commit finished.
    apply_files(git, pending, intent, history, true)?;
    // Rename first: an interrupted cleanup is never mistaken for a write to replay.
    let retired = staging_dir(&git.dir.join("local"))?;
    fs::rename(pending, &retired).map_err(|e| e.to_string())?;
    sync_dir(&git.dir.join("local")).map_err(|e| e.to_string())?;
    fs::remove_dir_all(retired).map_err(|e| e.to_string())?;
    Ok(head)
}

/// Make each new directory entry durable in its parent.
pub(super) fn create_parent(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(std::io::Error::other(format!(
                "{} is not a directory",
                path.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let parent = path.parent().expect("project files have a parent");
    create_parent(parent)?;
    fs::create_dir(path)?;
    sync_dir(parent)
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => {
            sync_dir(path.parent().expect("project file has a parent")).map_err(|e| e.to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Record a complete, validated working folder without changing its files.
pub(super) fn record_folder(
    git: &Git,
    files: &Files,
    parent: Option<&str>,
    entry: &LogEntry,
    timestamp: u64,
) -> Result<String, Fail> {
    record_folder_at(git, files, parent, entry, timestamp, None).map(|(head, _, _)| head)
}

pub(super) fn record_folder_at(
    git: &Git,
    files: &Files,
    parent: Option<&str>,
    entry: &LogEntry,
    timestamp: u64,
    step: Option<u64>,
) -> Result<(String, Files, super::file::Content), Fail> {
    let mut effective = files.clone();
    super::baseline::apply_recovered(git, parent, &mut effective)?;
    let content = super::folder::read(&effective)?;
    let mut intent = Intent::from_files(files, &effective, parent, entry, timestamp, true, true);
    if let Some(id) = step {
        intent.format = 4;
        intent.step = Some(StepWrite::Land { id, parent: None });
    }

    let head = publish(git, &intent, &effective)?
        .ok_or("Git did not record the recovered folder".to_owned())?;
    Ok((head, effective, content))
}

fn commit_files(git: &Git, intent: &Intent, parent: Option<&str>) -> Result<String, Fail> {
    let stage = staging_dir(&git.dir.join("local"))?;
    let index = stage.join("index");
    let indexed = |args: &[&str], input| {
        let mut command = git.command(args);
        command.env("GIT_INDEX_FILE", &index);
        git.call(command, input, git.timeout, &|| false)
    };
    if let Some(base) = parent {
        indexed(&["read-tree", base], None)?;
    } else {
        indexed(&["read-tree", "--empty"], None)?;
    }
    let payloads = intent.payloads();
    if intent.format < 3 && payloads.len() > intent.writes.len() {
        // Old full snapshots retained only their changed bytes. Freeze and validate the rest once.
        let mut frozen = Files::new();
        for (i, path) in payloads.iter().enumerate() {
            let stored = git.dir.join(PENDING).join(i.to_string());
            let bytes = match optional_bytes(&stored)? {
                Some(bytes) => bytes,
                None if i >= intent.writes.len() => {
                    let bytes =
                        read_regular(&checked_file(&git.dir, path)?).map_err(|e| e.to_string())?;
                    atomic_write(&stored, &bytes).map_err(|e| e.to_string())?;
                    bytes
                }
                None => return Err(format!("Missing stored project file {path}").into()),
            };
            frozen.insert((*path).clone(), bytes);
        }
        super::folder::read(&frozen)?;
    }
    let blobs: Vec<_> = payloads
        .into_iter()
        .enumerate()
        .filter(|(_, p)| !is_local(p))
        .collect();
    let mut entries = Vec::new();
    for batch in blobs.chunks(32) {
        let mut files = Vec::with_capacity(batch.len());
        for (i, _) in batch {
            files.push(
                super::recovery::open_regular(&git.dir.join(PENDING).join(i.to_string()))
                    .map_err(|why| why.to_string())?,
            );
        }
        let objects = git.hash_files(files)?;
        let objects = std::str::from_utf8(&objects).map_err(|e| e.to_string())?;
        if objects.lines().count() != batch.len() {
            return Err("Git did not store every captured project blob"
                .to_owned()
                .into());
        }
        for ((_, path), line) in batch.iter().zip(objects.lines()) {
            let blob = oid(line.as_bytes().to_vec())?;
            entries.extend_from_slice(format!("100644 {blob}\t{path}\0").as_bytes());
        }
    }
    if !entries.is_empty() {
        indexed(&["update-index", "-z", "--index-info"], Some(entries))?;
    }
    let mut removals: BTreeSet<_> = intent
        .removes
        .iter()
        .filter(|p| !is_local(p))
        .cloned()
        .collect();
    if let Some(base) = parent.filter(|_| intent.full_index) {
        for (_, path) in git.project_entries(base)? {
            if intent.tracked.binary_search(&path).is_err() {
                removals.insert(path);
            }
        }
    }
    if !removals.is_empty() {
        let mut paths = Vec::new();
        for path in removals {
            paths.extend_from_slice(path.as_bytes());
            paths.push(0);
        }
        indexed(
            &["update-index", "--force-remove", "-z", "--stdin"],
            Some(paths),
        )?;
    }
    let tree = oid(indexed(&["write-tree"], None)?)?;
    let (name, email) = author_identity(&intent.entry.author);
    let mut msg = commit_message(&intent.entry.label, &intent.entry.lines, intent.entry.rev);
    if let Some(StepWrite::Land { id, .. }) = &intent.step {
        msg.push_str(&format!("Step: {id}\n"));
    }
    let mut args = vec!["commit-tree", tree.as_str()];
    if let Some(old) = parent {
        args.extend(["-p", old]);
    }
    args.extend(["-m", &msg]);
    let date = format!("{} +0000", intent.timestamp);
    let mut command = git.command(&args);
    command
        .env("GIT_AUTHOR_NAME", name)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date);
    let new = oid(git.call(command, None, git.timeout, &|| false)?)?;
    atomic_write(&git.dir.join(PENDING).join("commit"), new.as_bytes())
        .map_err(|e| e.to_string())?;
    git.move_main_with_index(&new, parent, Some(&index))?;
    fs::remove_dir_all(stage).map_err(|why| why.to_string())?;
    Ok(new)
}

pub(super) fn oid(bytes: Vec<u8>) -> Result<String, String> {
    let s = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let oid = s.trim();
    if (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(oid.into())
    } else {
        Err("Git returned an invalid object ID".into())
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use crate::command::Author;
    use crate::projects::{file::Content, folder, recovery};

    #[test]
    fn interrupted_history_moves_keep_the_source_leaf_and_complete_the_destination() {
        if !std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|r| r.status.success())
        {
            return;
        }
        for after_ref in [false, true] {
            let dir = staging_dir(&std::env::temp_dir()).unwrap();
            fs::create_dir(dir.join("local")).unwrap();
            let git = Git {
                bin: "git".into(),
                dir: dir.clone(),
                timeout: std::time::Duration::from_secs(8),
                cancelled: Default::default(),
            };
            let entry = |rev, label: &str| LogEntry {
                rev,
                author: Author::User,
                label: label.into(),
                lines: Vec::new(),
            };
            let mut beat = Content::default();
            beat.project.brief = "First".into();
            let first = folder::files(&beat).unwrap();
            let root = write_step(
                &git,
                &Files::new(),
                &first,
                None,
                &entry(0, "New project"),
                1_700_000_000,
                StepWrite::Land {
                    id: 0,
                    parent: None,
                },
            )
            .unwrap()
            .unwrap();
            beat.project.tempo.bpm = 135.0;
            beat.project.brief = "Second".into();
            let second = folder::files(&beat).unwrap();
            let new = write_step(
                &git,
                &first,
                &second,
                Some(&root),
                &entry(1, "Edit"),
                1_700_000_001,
                StepWrite::Land {
                    id: 1,
                    parent: Some(0),
                },
            )
            .unwrap()
            .unwrap();
            let mut intent = Intent::from_files(
                &second,
                &first,
                Some(&new),
                &entry(2, "Undo Edit"),
                1_700_000_002,
                true,
                false,
            );
            intent.format = 4;
            intent.step = Some(StepWrite::Move {
                id: 0,
                target: root.clone(),
                keep: Some(1),
                choices: Default::default(),
            });
            let pending = prepare_intent(&git, &intent, &first).unwrap();
            if after_ref {
                apply_files(&git, &pending, &intent, true, false).unwrap();
                git.keep_line(1, &new).unwrap();
                git.run(&["read-tree", &root]).unwrap();
                git.move_main(&root, Some(&new)).unwrap();
            } else {
                // A crash between two visible writes.
                assert!(intent.writes.len() >= 2);
                atomic_write(&dir.join(&intent.writes[0]), &first[&intent.writes[0]]).unwrap();
            }
            let (_, files) = recovery::recover(&git, true).map_err(String::from).unwrap();
            assert_eq!(files, first);
            assert_eq!(git.main().unwrap().as_deref(), Some(root.as_str()));
            assert_eq!(
                String::from_utf8(
                    git.run(&["rev-parse", "refs/kapellmeister/lines/1"])
                        .unwrap()
                )
                .unwrap()
                .trim(),
                new
            );
            assert_eq!(git.run(&["rev-list", "--all", "--count"]).unwrap(), b"2\n");
            assert!(!has_pending(&dir).unwrap());
            // A previous Git version could leave either lock after moving main.
            // Simulate that cut point and preserve even a live writer's lock.
            if after_ref {
                git.run(&["pack-refs", "--all", "--prune"]).unwrap();
            }
            let mut redo = Intent::from_files(
                &first,
                &second,
                Some(&root),
                &entry(3, "Redo Edit"),
                1_700_000_003,
                true,
                false,
            );
            redo.format = 4;
            redo.step = Some(StepWrite::Move {
                id: 1,
                target: new.clone(),
                keep: None,
                choices: Default::default(),
            });
            let pending = prepare_intent(&git, &redo, &second).unwrap();
            apply_files(&git, &pending, &redo, true, false).unwrap();
            git.run(&["read-tree", &new]).unwrap();
            git.move_main(&new, Some(&root)).unwrap();
            let lock = if after_ref {
                ".git/packed-refs.lock"
            } else {
                ".git/refs/kapellmeister/lines/1.lock"
            };
            fs::write(dir.join(lock), b"another writer").unwrap();
            let (_, files) = recovery::recover(&git, true).map_err(String::from).unwrap();
            assert_eq!(files, second);
            assert_eq!(git.main().unwrap(), Some(new));
            assert_eq!(fs::read(dir.join(lock)).unwrap(), b"another writer");
            assert!(!has_pending(&dir).unwrap());
            fs::remove_dir_all(dir).unwrap();
        }
    }
}
