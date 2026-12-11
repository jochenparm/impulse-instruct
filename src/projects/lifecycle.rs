//! Locate named folders and convert a legacy project only when it is opened.
use crate::conductor::View;
use crate::engine::supervisor::{CaptureAt, CapturedStates};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::file::{Content, decode, valid_name};
use super::journal::{Journal, JournalHandle};
use super::{Handle, Listed};

pub(super) const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) struct OpenFolder {
    pub name: String,
    pub journal: JournalHandle,
    pub initial: Content,
    pub label: String,
    stage: Option<PathBuf>,
}

pub(super) struct Directory {
    root: PathBuf,
    home: PathBuf,
}

fn reason(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

impl Directory {
    pub fn new(home: PathBuf) -> Result<Self, String> {
        let root = home.join("projects");
        fs::create_dir_all(&root).map_err(|e| reason(&root, e))?;
        Ok(Self { home, root })
    }

    pub fn claim(&self) -> Result<fs::File, String> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.root)
            .map_err(|e| reason(&self.root, e))?;
        super::recovery::lock_file(file, &self.root)
    }

    pub fn list(&self) -> Result<Vec<Listed>, String> {
        let mut seen = BTreeMap::new();
        for entry in fs::read_dir(&self.root).map_err(|e| reason(&self.root, e))? {
            let entry = entry.map_err(|e| reason(&self.root, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| reason(&path, e))?;
            let folder = kind.is_dir();
            let key = if folder {
                path.file_name()
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "kmproj") {
                path.file_stem()
            } else {
                continue;
            };
            let Some(name) = key
                .and_then(|n| n.to_str())
                .filter(|n| valid_name(n).is_ok())
            else {
                continue;
            };
            if !folder && self.root.join(name).is_dir() {
                continue;
            }
            let error = if folder {
                super::recovery::inspect_folder(&path).err()
            } else {
                fs::read(&path)
                    .map_err(|e| reason(&path, e))
                    .and_then(|b| decode(&b))
                    .err()
            };
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|d| d.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            seen.insert(
                name.to_owned(),
                Listed {
                    name: name.to_owned(),
                    modified,
                    error,
                },
            );
        }
        Ok(seen.into_values().collect())
    }

    pub fn startup(&self) -> Result<OpenFolder, String> {
        self.recover_rename()?;
        if let Some(name) = self.selection()? {
            return self.open(&name);
        }
        let entries = self.list()?;
        if let Some(first) = entries.iter().find(|p| self.root.join(&p.name).is_dir()) {
            return self.open(&first.name);
        }
        let autosave = self.home.join("autosave.kmproj");
        match super::recovery::read_regular(&autosave) {
            Ok(bytes) => match decode(&bytes) {
                Ok(saved) => return self.create("Recovered", saved.content, "Recovered autosave"),
                Err(why) => log::warn!("{} could not be recovered: {why}", autosave.display()),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => log::warn!("{} could not be recovered: {e}", autosave.display()),
        }
        self.create("Untitled", Content::default(), "New project")
    }

    fn selection(&self) -> Result<Option<String>, String> {
        let path = self.home.join("current-project");
        match super::recovery::read_regular_limit(&path, 1024) {
            Ok(bytes) => {
                let name = std::str::from_utf8(&bytes)
                    .map_err(|why| reason(&path, why))?
                    .trim_end();
                valid_name(name)?;
                Ok(Some(name.to_owned()))
            }
            Err(why) if why.kind() == ErrorKind::NotFound => Ok(None),
            Err(why) => Err(reason(&path, why)),
        }
    }

    fn recover_rename(&self) -> Result<(), String> {
        let path = self.home.join("pending-project-rename");
        let bytes = match super::recovery::read_regular_limit(&path, 2048) {
            Ok(bytes) => bytes,
            Err(why) if why.kind() == ErrorKind::NotFound => return Ok(()),
            Err(why) => return Err(reason(&path, why)),
        };
        let (old, new): (String, String) =
            serde_json::from_slice(&bytes).map_err(|why| reason(&path, why))?;
        valid_name(&old)?;
        valid_name(&new)?;
        let folder_exists = |name: &str| match super::recovery::file_type(&self.root.join(name))? {
            None => Ok(false),
            Some(kind) if kind.is_dir() => {
                if let super::git::Owner::Foreign(why) = super::git::owner(&self.root.join(name)) {
                    return Err(why);
                }
                Ok(true)
            }
            Some(_) => Err(format!("Invalid project folder {name}")),
        };
        let current = match (folder_exists(&old)?, folder_exists(&new)?) {
            (true, false) => old,
            (false, true) => new,
            _ => return Err("Cannot determine which folder owns the interrupted rename".into()),
        };
        super::recovery::sync_dir(&self.root).map_err(|why| reason(&self.root, why))?;
        self.write_selection(&current)?;
        self.clear_rename()
    }

    fn clear_rename(&self) -> Result<(), String> {
        let path = self.home.join("pending-project-rename");
        fs::remove_file(&path)
            .and_then(|()| super::recovery::sync_dir(&self.home))
            .map_err(|why| reason(&path, why))
    }

    pub fn remember(&self, name: &str) -> Result<(), String> {
        self.recover_rename()?;
        self.write_selection(name)
    }

    fn write_selection(&self, name: &str) -> Result<(), String> {
        let path = self.home.join("current-project");
        super::recovery::atomic_write(&path, name.as_bytes()).map_err(|e| reason(&path, e))
    }

    pub fn open(&self, name: &str) -> Result<OpenFolder, String> {
        valid_name(name)?;
        let dst = self.root.join(name);
        match dst.symlink_metadata() {
            Ok(m) if m.is_dir() => Self::read_folder(name, dst, None),
            Ok(_) => Err(format!("“{name}” is not a project folder")),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let old = self.root.join(format!("{name}.kmproj"));
                let bytes = super::recovery::read_regular(&old).map_err(|e| reason(&old, e))?;
                self.create_named(
                    name,
                    decode(&bytes)?.content,
                    &format!("Imported from {name}.kmproj"),
                )
            }
            Err(e) => Err(reason(&dst, e)),
        }
    }

    fn read_folder(
        name: &str,
        path: PathBuf,
        stage: Option<PathBuf>,
    ) -> Result<OpenFolder, String> {
        let journal = Journal::start(path);
        let content = journal.flush(WAIT).and_then(|()| {
            journal
                .recovered()
                .ok_or_else(|| format!("Project “{name}” has no saved state"))
        });
        let initial = match content {
            Ok(saved) => saved.content.clone(),
            Err(why) => {
                if let Some(path) = &stage {
                    Self::discard_stage(&journal, path)?;
                }
                return Err(why);
            }
        };
        Ok(OpenFolder {
            name: name.to_owned(),
            initial,
            journal,
            label: format!("Open “{name}”"),
            stage,
        })
    }

    fn discard_stage(journal: &JournalHandle, stage: &Path) -> Result<(), String> {
        let _ = journal.finish(None, WAIT);
        let _writer = super::recovery::try_lock_folder(stage)?;
        let git = super::git::Git {
            bin: "git".into(),
            dir: stage.into(),
            timeout: WAIT,
            cancelled: Arc::default(),
        };
        let _helpers = git.wait_for_orphans()?;
        fs::remove_dir_all(stage).map_err(|why| reason(stage, why))
    }

    pub fn create(
        &self,
        initial_name: &str,
        content: Content,
        label: &str,
    ) -> Result<OpenFolder, String> {
        for number in 1.. {
            let name = if number == 1 {
                initial_name.to_owned()
            } else {
                format!("{initial_name} {number}")
            };
            if !self
                .root
                .join(&name)
                .try_exists()
                .map_err(|e| e.to_string())?
                && !self
                    .root
                    .join(format!("{name}.kmproj"))
                    .try_exists()
                    .map_err(|e| e.to_string())?
            {
                return self.create_named(&name, content, label);
            }
        }
        unreachable!()
    }

    fn create_named(
        &self,
        name: &str,
        initial: Content,
        label: &str,
    ) -> Result<OpenFolder, String> {
        valid_name(name)?;
        let stage = super::recovery::staging_dir(&self.root)?;
        let journal = Journal::start(stage.clone());
        let build = || {
            journal.flush(WAIT)?;
            journal.initialize(&initial, label)?;
            Ok(OpenFolder {
                name: name.to_owned(),
                journal: journal.clone(),
                initial,
                label: label.to_owned(),
                stage: Some(stage.clone()),
            })
        };
        let result = build();
        if result.is_err() {
            Self::discard_stage(&journal, &stage)?;
        }
        result
    }

    pub fn duplicate(&self, folder: &OpenFolder, name: &str) -> Result<OpenFolder, String> {
        self.available(name)?;
        let stage = super::recovery::staging_dir(&self.root)?;
        if let Err(why) = folder.journal.duplicate_to(&stage) {
            let _ = fs::remove_dir_all(&stage);
            return Err(why);
        }
        Self::read_folder(name, stage.clone(), Some(stage))
    }

    pub fn rename(&self, folder: &mut OpenFolder, name: &str) -> Result<(), String> {
        self.recover_rename()?;
        self.available(name)?;
        if self.selection()?.as_deref() != Some(&folder.name) {
            return Err("The selected project changed before rename".into());
        }
        let intent = self.home.join("pending-project-rename");
        let bytes = serde_json::to_vec(&(&folder.name, name)).map_err(|e| e.to_string())?;
        super::recovery::atomic_write(&intent, &bytes).map_err(|why| reason(&intent, why))?;
        let old = self.root.join(&folder.name);
        let new = self.root.join(name);
        let result = folder
            .journal
            .rename_to(&new)
            .and_then(|()| self.write_selection(name));
        if let Err(why) = result {
            if folder.journal.status().dir == new
                && let Err(rollback) = folder.journal.rename_to(&old)
            {
                if folder.journal.status().dir == new {
                    folder.name = name.to_owned();
                }
                return Err(format!("{why}. Could not restore the folder: {rollback}"));
            }
            self.recover_rename()?;
            return Err(why);
        }
        folder.name = name.to_owned();
        self.clear_rename()
    }

    fn available(&self, name: &str) -> Result<(), String> {
        valid_name(name)?;
        if self
            .root
            .join(name)
            .try_exists()
            .map_err(|e| e.to_string())?
            || self
                .root
                .join(format!("{name}.kmproj"))
                .try_exists()
                .map_err(|e| e.to_string())?
        {
            return Err(format!("There is already a project named “{name}”"));
        }
        Ok(())
    }
}

impl Handle {
    pub(super) fn capture(
        &self,
        at: CaptureAt,
        timeout: Duration,
    ) -> Result<(Arc<View>, Option<CapturedStates>), String> {
        let view = self.0.conductor.view();
        let capture = self
            .0
            .capture
            .get()
            .map(|capture| capture(view.epoch(), view.session.project.rev, at, timeout))
            .transpose()?;
        if capture
            .as_ref()
            .is_some_and(|c| c.epoch != view.epoch() || c.revision != view.session.project.rev)
        {
            return Err("The project changed during plugin capture".into());
        }
        Ok((view, capture))
    }

    pub(super) fn persist(
        &self,
        at: CaptureAt,
        name: Option<(&str, crate::command::Author)>,
        timeout: Duration,
    ) -> Result<(u64, Option<CapturedStates>), String> {
        let deadline = Instant::now() + timeout;
        let (view, mut capture) = self.capture(at, timeout)?;
        let rev = view.session.project.rev;
        let stamp = capture.as_ref().map(|c| (c.engine_instance, c.sequence));
        use super::sound::SoundUpdate;
        let states = capture
            .as_mut()
            .map_or(SoundUpdate::Stored, SoundUpdate::captured);
        self.0
            .conductor
            .persist_sounds(rev, stamp, states, name.map(|(n, a)| (n.to_owned(), a)))
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| format!("The project did not finish writing: {e}"))??;
        Ok((rev, capture))
    }

    pub(super) fn listen_for_cursor_moves(&self) -> Result<(), String> {
        let (tx, rx) = crossbeam_channel::unbounded::<crate::conductor::CursorMove>();
        let projects = Arc::downgrade(&self.0);
        std::thread::Builder::new()
            .name("project-cursor".into())
            .spawn(move || {
                for request in rx {
                    let Some(inner) = projects.upgrade() else {
                        break;
                    };
                    let handle = Handle(inner, Some(request.epoch));
                    let result = handle.move_cursor(&request).unwrap_or_else(|why| {
                        log::warn!("project history: {why}");
                        None
                    });
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|e| e.to_string())?;
        self.0.conductor.cursor_writer(tx);
        Ok(())
    }

    fn move_cursor(
        &self,
        request: &crate::conductor::CursorMove,
    ) -> Result<Option<String>, String> {
        let _op = self.operation()?;
        use crate::conductor::CursorAction;
        let view = self.0.conductor.view();
        let can_move = match request.action {
            CursorAction::Undo => view.undo.is_some(),
            CursorAction::Redo => view.redo.is_some(),
            CursorAction::GoTo(step) => view
                .history
                .iter()
                .position(|s| s.id == step)
                .is_some_and(|i| i + 1 != view.history_cursor),
        };
        let rev = view.session.project.rev;
        if !can_move
            || request.edit_revision != view.edit_revision
            || request.revision.is_some_and(|expected| rev != expected)
        {
            return Ok(None);
        }
        let (captured_rev, source) = self.persist(CaptureAt::CursorMove, None, WAIT)?;
        if captured_rev != rev {
            return Ok(None);
        }
        let stamp = source.as_ref().map(|c| (c.engine_instance, c.sequence));
        let moved = self
            .0
            .conductor
            .apply_cursor(request.action, rev, stamp)
            .recv_timeout(WAIT)
            .map_err(|why| why.to_string())?;
        if moved.is_some()
            && let Some(source) = source
        {
            source.cursor_applied();
        }
        Ok(moved)
    }

    pub(super) fn install(
        &self,
        next: &OpenFolder,
        author: crate::command::Author,
        expected: Option<u64>,
    ) -> Result<u64, String> {
        let content = &next.initial;
        let rev = expected.unwrap_or_else(|| self.0.conductor.view().session.project.rev);
        let session = crate::command::Session {
            project: content.project.clone(),
            perf: content.perf.clone(),
        };
        let previous_name = self
            .0
            .active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .name
            .clone();
        let new_path = self.0.directory.root.join(&next.name);
        let mut changing_selection = false;
        let install = || {
            if expected.is_some() {
                self.0.directory.recover_rename()?;
                if self
                    .0
                    .directory
                    .selection()?
                    .is_some_and(|selected| selected != previous_name)
                {
                    return Err("The current project selection changed".into());
                }
            }
            if next.stage.is_some() {
                if self.0.conductor.view().session.project.rev != rev {
                    return Err("The project changed while opening".into());
                }
                next.journal.rename_to(&new_path)?;
            }
            changing_selection = true;
            self.0.directory.remember(&next.name)?;
            self.0
                .conductor
                .open_folder(
                    rev,
                    session,
                    content.states.clone(),
                    author,
                    &next.label,
                    next.journal.sender(),
                )
                .recv()
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(str::to_owned))
        };
        let new_rev = match install() {
            Ok(rev) => rev,
            Err(error) => {
                if changing_selection && previous_name != next.name {
                    let directory = &self.0.directory;
                    match directory.selection() {
                        Ok(Some(selected)) if selected == previous_name => {}
                        Ok(Some(selected)) if selected != next.name => {
                            return Err(format!(
                                "{error}. The current selection changed to {selected}"
                            ));
                        }
                        _ => directory.remember(&previous_name).map_err(|why| {
                            format!(
                                "{error}. Could not restore the selection of {previous_name}: {why}"
                            )
                        })?,
                    }
                }
                if let Some(stage) = &next.stage {
                    if next.journal.status().dir == new_path {
                        next.journal.rename_to(stage).map_err(|why| {
                            format!("{error}. Could not withdraw {}: {why}", next.name)
                        })?;
                    }
                    Directory::discard_stage(&next.journal, stage)?;
                }
                return Err(error);
            }
        };
        let mut active = next.clone();
        active.stage = None;
        *self.0.active.write().unwrap_or_else(|e| e.into_inner()) = active;
        Ok(new_rev)
    }
}
