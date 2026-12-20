//! Locate named folders and convert a legacy project only when it is opened.
use crate::conductor::View;
use crate::engine::supervisor::{CaptureAt, CapturedStates};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
    pub startup_notice: Option<String>,
    stage: Option<PathBuf>,
}

pub(super) struct Directory {
    root: PathBuf,
    home: PathBuf,
    unavailable: Mutex<Option<Listed>>,
}

fn reason(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

impl Directory {
    pub fn new(home: PathBuf) -> Result<Self, String> {
        let root = home.join("projects");
        fs::create_dir_all(&root).map_err(|e| reason(&root, e))?;
        Ok(Self {
            home,
            root,
            unavailable: Mutex::default(),
        })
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
        if let Some(entry) = self
            .unavailable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            seen.entry(entry.name.clone())
                .and_modify(|row| row.error.clone_from(&entry.error))
                .or_insert_with(|| entry.clone());
        }
        Ok(seen.into_values().collect())
    }

    pub fn startup(&mut self) -> Result<OpenFolder, String> {
        self.recover_rename()?;
        let selected = match self.selection() {
            Ok(Some(name)) => Some(name),
            Ok(None) => self
                .list()?
                .into_iter()
                .find(|p| self.root.join(&p.name).is_dir())
                .map(|p| p.name),
            Err(why) => {
                return self.start_empty(Some(format!(
                    "Could not read the last project selection. {why}"
                )));
            }
        };
        if let Some(name) = selected {
            return match self.open(&name) {
                Ok(folder) => Ok(folder),
                Err(why) => {
                    let notice = format!("Could not open “{name}”. {why}");
                    *self
                        .unavailable
                        .get_mut()
                        .unwrap_or_else(|e| e.into_inner()) = Some(Listed {
                        name,
                        modified: 0,
                        error: Some(why),
                    });
                    self.start_empty(Some(notice))
                }
            };
        }
        let autosave = self.home.join("autosave.kmproj");
        match super::recovery::read_regular(&autosave) {
            Ok(bytes) => match decode(&bytes) {
                Ok(saved) => {
                    return self.create(
                        "Recovered",
                        saved.content,
                        saved.media,
                        "Recovered autosave",
                    );
                }
                Err(why) => log::warn!("{} could not be recovered: {why}", autosave.display()),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => log::warn!("{} could not be recovered: {e}", autosave.display()),
        }
        self.start_empty(None)
    }

    fn start_empty(&self, issue: Option<String>) -> Result<OpenFolder, String> {
        let mut folder = self.create(
            "Untitled",
            Content::default(),
            Default::default(),
            "New project",
        )?;
        folder.startup_notice =
            issue.map(|why| format!("{why} Started “{}” as an empty project.", folder.name));
        Ok(folder)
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
                let saved = decode(&bytes)?;
                self.create_named(
                    name,
                    saved.content,
                    saved.media,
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
            startup_notice: None,
            stage,
        })
    }

    fn discard_stage(journal: &JournalHandle, stage: &Path) -> Result<(), String> {
        let _ = journal.finish(None, WAIT);
        Self::remove_idle_stage(stage, WAIT)
    }

    fn remove_idle_stage(stage: &Path, timeout: Duration) -> Result<(), String> {
        let _writer = super::recovery::try_lock_folder(stage)?;
        let git = super::git::Git {
            bin: "git".into(),
            dir: stage.into(),
            timeout,
            cancelled: Arc::default(),
        };
        let _helpers = git.wait_for_orphans()?;
        fs::remove_dir_all(stage).map_err(|why| reason(stage, why))
    }

    pub fn create(
        &self,
        initial_name: &str,
        content: Content,
        media: super::media::Sources,
        label: &str,
    ) -> Result<OpenFolder, String> {
        for number in 1.. {
            let name = if number == 1 {
                initial_name.to_owned()
            } else {
                format!("{initial_name} {number}")
            };
            if self
                .unavailable
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|p| p.name == name)
            {
                continue;
            }
            if super::recovery::file_type(&self.root.join(&name))?.is_none()
                && super::recovery::file_type(&self.root.join(format!("{name}.kmproj")))?.is_none()
            {
                return self.create_named(&name, content, media, label);
            }
        }
        unreachable!()
    }

    fn create_named(
        &self,
        name: &str,
        initial: Content,
        media: super::media::Sources,
        label: &str,
    ) -> Result<OpenFolder, String> {
        valid_name(name)?;
        let stage = super::recovery::staging_dir(&self.root)?;
        let journal = match Journal::stage(stage.clone(), &initial, label) {
            Ok(journal) => journal,
            Err(why) => {
                Self::remove_idle_stage(&stage, WAIT)?;
                return Err(why);
            }
        };
        // The journal claims an empty stage. Finish its media before publishing it.
        if let Err(why) = media.install(&stage, &initial.project) {
            Self::discard_stage(&journal, &stage)?;
            return Err(why);
        }
        Ok(OpenFolder {
            name: name.to_owned(),
            journal,
            initial,
            label: label.to_owned(),
            startup_notice: None,
            stage: Some(stage),
        })
    }

    pub fn duplicate(
        &self,
        name: &str,
        copy: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<OpenFolder, String> {
        self.available(name)?;
        let stage = super::recovery::staging_dir(&self.root)?;
        if let Err(why) = copy(&stage) {
            // A failed destination Git command can still have a helper in the staged copy.
            Self::remove_idle_stage(&stage, Duration::ZERO)
                .map_err(|e| format!("{why}. Could not remove {}: {e}", stage.display()))?;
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
        let deadline = Instant::now() + timeout;
        let mut view = self
            .0
            .conductor
            .prepare_boundary(self.1)
            .recv_timeout(timeout)
            .map_err(|why| why.to_string())??;
        let timeout = deadline.saturating_duration_since(Instant::now());
        let capture = self
            .0
            .capture
            .get()
            .map(|capture| capture(view.epoch(), view.session.project.rev, at, timeout))
            .transpose()?;
        // The supervisor finishes an admitted sound load before it captures
        // Close. Pair its bytes with that exact revision in this same project.
        if at == CaptureAt::Close && capture.is_some() {
            let current = self.0.conductor.view();
            if current.epoch() == view.epoch() && current.closing_from(view.session.project.rev) {
                view = current;
            }
        }
        if capture
            .as_ref()
            .is_some_and(|c| c.epoch != view.epoch() || c.revision != view.session.project.rev)
        {
            return Err("The project changed during plugin capture".into());
        }
        if let Some(snapshot) = &capture {
            // Frozen devices intentionally have no helper. The journal still
            // needs the unavailable flag to retain their last saved states.
            let project = &view.session.project;
            let plugins: Vec<_> = snapshot
                .unavailable
                .iter()
                .filter_map(|(slot, plugin)| {
                    use crate::engine::supervisor::SlotKey;
                    let frozen = |id| project.track(id).is_some_and(|t| t.frozen.is_some());
                    let name = match *slot {
                        SlotKey::Instrument { track } if frozen(track) => return None,
                        SlotKey::Instrument { track } => {
                            format!("{plugin} (track {} instrument)", track.0)
                        }
                        SlotKey::Insert { insert } => {
                            if let Some((crate::model::StripRef::Track { track }, _, _)) =
                                project.insert(insert)
                                && frozen(track)
                            {
                                return None;
                            }
                            format!("{plugin} (insert {})", insert.0)
                        }
                    };
                    Some(name)
                })
                .collect();
            let warning = if plugins.is_empty() {
                None
            } else {
                let name = &self.0.active.read().unwrap_or_else(|e| e.into_inner()).name;
                Some(format!(
                    "Could not read the current sound in “{name}” for {}. The last known sound is kept where available.",
                    plugins.join(", ")
                ))
            };
            *self
                .0
                .capture_warning
                .write()
                .unwrap_or_else(|e| e.into_inner()) = warning;
        }
        Ok((view, capture))
    }

    pub(super) fn persist(
        &self,
        at: CaptureAt,
        name: Option<(&str, crate::command::Author)>,
        timeout: Duration,
    ) -> Result<(u64, Option<CapturedStates>), String> {
        let journal = self
            .0
            .active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .journal
            .clone();
        journal.check_running()?;
        let deadline = Instant::now() + timeout;
        let (view, mut capture) = self.capture(at, timeout)?;
        let rev = view.session.project.rev;
        let stamp = capture.as_ref().map(|c| (c.engine_instance, c.sequence));
        use super::sound::SoundUpdate;
        let states = capture
            .as_mut()
            .map_or(SoundUpdate::Stored, SoundUpdate::captured);
        let tag = name.as_ref().map(|(name, _)| name.to_string());
        let (written, receipt) = self.0.conductor.persist_snapshot(
            rev,
            stamp,
            states,
            name.map(|(n, a)| (n.to_owned(), a)),
        );
        written
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                crossbeam_channel::RecvTimeoutError::Disconnected => {
                    super::journal::WRITER_STOPPED.to_owned()
                }
                crossbeam_channel::RecvTimeoutError::Timeout => {
                    format!("The project did not finish writing: {e}")
                }
            })??;
        let (rev, step) = receipt.recv().map_err(|e| e.to_string())?;
        if let Some(tag) = tag {
            // The tag is durable. A busy window may receive its notification after this call returns.
            let _ = self
                .0
                .conductor
                .checkpoint_named(view.epoch(), step, tag)
                .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        Ok((rev, capture))
    }

    pub(super) fn listen_for_cursor_moves(&self) -> Result<(), String> {
        let (tx, rx) = crossbeam_channel::unbounded::<super::sound::CursorCapture>();
        let projects = Arc::downgrade(&self.0);
        std::thread::Builder::new()
            .name("project-cursor".into())
            .spawn(move || {
                for request in rx {
                    let Some(inner) = projects.upgrade() else {
                        break;
                    };
                    if let Some(capture) = inner.capture.get() {
                        request.sample(capture);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        self.0.conductor.cursor_writer(tx);
        Ok(())
    }

    pub(super) fn install(
        &self,
        next: &OpenFolder,
        author: crate::command::Author,
        expected: Option<u64>,
    ) -> Result<u64, String> {
        let content = &next.initial;
        let rev = expected.unwrap_or_else(|| self.0.conductor.view().session.project.rev);
        let mut project = content.project.clone();
        next.journal.media.begin_session(self.0.sample_rate);
        next.journal
            .media
            .hydrate(&mut project, &next.journal.status().dir);
        let session = crate::command::Session {
            project,
            perf: content.perf.clone(),
        };
        let recovered = next
            .journal
            .history()?
            .map(|saved| {
                crate::conductor::history::ProjectHistory::from_saved(
                    saved,
                    crate::conductor::history::Snapshot::new(
                        session.project.clone(),
                        content.states.clone(),
                    ),
                )
                .map(Box::new)
            })
            .transpose()?;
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
                // A requested switch must verify the destination before replacing
                // the source. Startup has no outgoing project to protect.
                if expected.is_some() {
                    next.journal.flush(WAIT)?;
                }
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
                    recovered,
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
        self.0
            .directory
            .unavailable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_if(|p| p.name == next.name);
        let mut active = next.clone();
        active.stage = None;
        *self.0.active.write().unwrap_or_else(|e| e.into_inner()) = active;
        Ok(new_rev)
    }
}

#[cfg(test)]
#[test]
fn listing_observes_a_complete_save_and_still_reports_a_lost_track() {
    use super::{folder, recovery};
    use std::sync::mpsc;

    let home = recovery::staging_dir(&std::env::temp_dir()).unwrap();
    let directory = Directory::new(home.clone()).unwrap();
    let dir = directory.root.join("Song");
    let mut content = Content::default();
    content
        .project
        .tracks
        .push(Arc::new(crate::model::Track::new(
            crate::model::TrackId(0),
            "Bass".into(),
            crate::model::Role::Bass,
        )));
    content.project.next_id = 1;
    let mut files = folder::files(&content).unwrap();
    let track = "tracks/0/track.json";
    let bytes = files.remove(track).unwrap();
    fs::create_dir_all(dir.join("tracks/0")).unwrap();
    fs::create_dir(dir.join("local")).unwrap();
    let writer = fs::File::open(&dir).unwrap();
    writer.lock().unwrap();
    for (path, data) in files {
        fs::write(dir.join(path), data).unwrap();
    }
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        let listing = &directory;
        scope.spawn(move || send.send(listing.list()).unwrap());
        assert!(matches!(
            receive.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        fs::write(dir.join(track), bytes).unwrap();
        drop(writer);
        let rows = receive.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(rows[0].error, None);
    });
    fs::remove_file(dir.join(track)).unwrap();
    let rows = directory.list().unwrap();
    assert!(rows[0].error.as_ref().unwrap().contains("track 0"));
    fs::remove_dir_all(home).unwrap();
}

#[cfg(test)]
#[test]
fn a_failed_duplicate_keeps_its_stage_while_a_git_helper_holds_it() {
    let home = super::recovery::staging_dir(&std::env::temp_dir()).unwrap();
    let directory = Directory::new(home.clone()).unwrap();
    let mut held = None;
    let result = directory.duplicate("Copy", |stage| {
        fs::create_dir(stage.join("local")).unwrap();
        let lock = fs::File::create_new(stage.join("local/git-errors")).unwrap();
        lock.lock().unwrap();
        held = Some((stage.to_owned(), lock));
        Err("copy failed".into())
    });
    assert!(result.is_err());
    let (stage, lock) = held.unwrap();
    assert!(
        stage.join("local/git-errors").is_file(),
        "the destination helper still owns this stage"
    );
    assert!(!directory.root.join("Copy").exists());
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}
