//! Locate named folders and convert a legacy project only when it is opened.
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use super::file::{Content, decode, valid_name};
use super::journal::{Journal, JournalHandle};
use super::{Handle, Listed};

const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) struct OpenFolder {
    pub name: String,
    pub journal: JournalHandle,
    pub initial: Content,
    pub label: String,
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
        let selected = self.home.join("current-project");
        match fs::read_to_string(&selected) {
            Ok(name) => return self.open(name.trim_end()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(reason(&selected, e)),
        }
        let entries = self.list()?;
        if let Some(first) = entries.iter().find(|p| self.root.join(&p.name).is_dir()) {
            return self.open(&first.name);
        }
        let autosave = self.home.join("autosave.kmproj");
        match fs::read(&autosave) {
            Ok(bytes) => self.create("Recovered", decode(&bytes)?.content, "Recovered autosave"),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.create("Untitled", Content::default(), "New project")
            }
            Err(e) => Err(reason(&autosave, e)),
        }
    }

    pub fn remember(&self, name: &str) -> Result<(), String> {
        let path = self.home.join("current-project");
        super::recovery::atomic_write(&path, name.as_bytes()).map_err(|e| reason(&path, e))
    }

    pub fn open(&self, name: &str) -> Result<OpenFolder, String> {
        valid_name(name)?;
        let dst = self.root.join(name);
        match dst.symlink_metadata() {
            Ok(m) if m.is_dir() => {
                let journal = Journal::start(dst);
                journal.flush(WAIT)?;
                let initial = journal
                    .recovered()
                    .ok_or_else(|| format!("Project “{name}” has no saved state"))?
                    .content
                    .clone();
                Ok(OpenFolder {
                    name: name.to_owned(),
                    initial,
                    journal,
                    label: format!("Open “{name}”"),
                })
            }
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
        let dst = self.root.join(name);
        let stage = super::recovery::staging_dir(&self.root)?;
        let journal = Journal::start(stage.clone());
        let build = || {
            journal.flush(WAIT)?;
            journal.initialize(&initial, label)?;
            journal.rename_to(&dst)?;
            Ok(OpenFolder {
                name: name.to_owned(),
                journal: journal.clone(),
                initial,
                label: label.to_owned(),
            })
        };
        let result = build();
        if result.is_err() {
            journal.close(None, WAIT);
            let _ = fs::remove_dir_all(stage);
        }
        result
    }

    pub fn duplicate(&self, folder: &OpenFolder, name: &str) -> Result<OpenFolder, String> {
        let target = self.root.join(name);
        self.available(name)?;
        folder.journal.duplicate_to(&target)?;
        self.open(name)
    }

    pub fn rename(&self, folder: &mut OpenFolder, name: &str) -> Result<(), String> {
        self.available(name)?;
        folder.journal.rename_to(&self.root.join(name))?;
        folder.name = name.to_owned();
        Ok(())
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
    pub(super) fn capture(&self) -> Result<(u64, Content), String> {
        let view = self.0.conductor.view();
        let rev = view.session.project.rev;
        let states = match self.0.states.get() {
            Some(states) => states(rev, true)?,
            None => view
                .opened
                .as_ref()
                .map(|o| o.states.clone())
                .unwrap_or_default(),
        };
        Ok((
            rev,
            Content::of(&view.session.project, &view.session.perf, states),
        ))
    }

    pub(super) fn persist(
        &self,
        _journal: &JournalHandle,
        name: Option<(&str, crate::command::Author)>,
    ) -> Result<u64, String> {
        let (rev, content) = self.capture()?;
        self.0
            .conductor
            .persist_journal(rev, content.states, name.map(|(n, a)| (n.to_owned(), a)))
            .recv_timeout(WAIT)
            .map_err(|e| format!("The project did not finish writing: {e}"))??;
        Ok(rev)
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
        // The destination is locked and the outgoing write is durable before the selection moves.
        self.0.directory.remember(&next.name)?;
        let result = self
            .0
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
            .and_then(|r| r.map_err(str::to_owned));
        let new_rev = match result {
            Ok(rev) => rev,
            Err(error) => {
                if previous_name != next.name {
                    self.0.directory.remember(&previous_name).map_err(|why| {
                        format!(
                            "{error}. Could not restore the selection of {previous_name}: {why}"
                        )
                    })?;
                }
                return Err(error);
            }
        };
        *self.0.active.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        Ok(new_rev)
    }
}
