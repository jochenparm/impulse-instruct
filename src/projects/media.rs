//! Original audio is immutable and shared across every revision of a project.
//! Portable files carry only the sources used by the exported revision.
mod decode;
mod import;
pub(super) use decode::Pool;
pub use decode::at_rate;
pub use import::{Destination, Imported, Prepared};

use crate::model::{Project, audio::MediaRef};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rustix::fs::{Mode, OFlags, openat};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) type Archive = BTreeMap<String, String>;

pub(crate) fn digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

impl MediaRef {
    /// Prepare a lossless, immutable source without touching the filesystem.
    pub fn recorded(rate: u32, frames: Vec<[f32; 2]>) -> Result<Self, String> {
        use crate::model::audio::Pcm;
        use std::sync::{Arc, Mutex};
        if rate == 0 || frames.is_empty() {
            return Err("a recording needs samples and a sample rate".into());
        }
        let mut bytes = crate::audio::stereo_header(rate, frames.len())
            .ok_or("recording exceeds the WAV size limit")?;
        bytes.reserve(frames.len() * 8);
        for &sample in frames.as_flattened() {
            if !sample.is_finite() {
                return Err("non-finite sample in recording".into());
            }
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let sha256 = digest(&bytes);
        let mut pcm = Pcm::new(rate, frames);
        pcm.pending = Some(Arc::new(Mutex::new(bytes)));
        Ok(Self {
            sha256,
            ext: "wav".into(),
            frames: pcm.samples.len() as u64,
            sample_rate: rate,
            channels: 2,
            pcm: Some(Arc::new(pcm)),
        })
    }

    fn pending(&self) -> Option<std::sync::MutexGuard<'_, Vec<u8>>> {
        let pcm = self.pcm()?;
        let bytes = pcm
            .original
            .as_ref()
            .unwrap_or(pcm)
            .pending
            .as_ref()?
            .lock()
            .unwrap();
        (!bytes.is_empty()).then_some(bytes)
    }
}

pub(super) fn save_recordings(root: &Path, project: &Project) -> Result<(), String> {
    for source in recordings(project) {
        if let Some(mut bytes) = source.pending() {
            store(root, source, &bytes)?;
            *bytes = Vec::new();
        }
    }
    Ok(())
}

pub(super) fn copy_recordings(root: &Path, project: &Project) -> Result<(), String> {
    for source in recordings(project) {
        if let Some(bytes) = source.pending() {
            store(root, source, &bytes)?;
        }
    }
    Ok(())
}

fn name(source: &MediaRef) -> Result<String, String> {
    source.check()?;
    Ok(format!("{}.{}", source.sha256, source.ext))
}

fn recordings(project: &Project) -> impl Iterator<Item = &MediaRef> {
    project.tracks.iter().flat_map(|t| {
        t.clips
            .iter()
            .flat_map(|clip| clip.recordings())
            .chain(t.frozen.iter().flat_map(|f| f.media()))
    })
}

fn sources(project: &Project) -> Result<BTreeMap<String, &MediaRef>, String> {
    let mut sources = BTreeMap::new();
    for source in recordings(project) {
        if let Some(other) = sources.insert(name(source)?, source)
            && other != source
        {
            return Err("conflicting descriptions of the same audio file".into());
        }
    }
    Ok(sources)
}

fn check(source: &MediaRef, bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() || digest(bytes) != source.sha256 {
        return Err(format!("audio file {} is damaged", name(source)?));
    }
    Ok(())
}

// Keep the directory open across publication, even if the project is renamed.
fn directory(root: &Path, create: bool) -> io::Result<File> {
    use rustix::fs::{CWD, mkdirat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let project = File::from(openat(CWD, root, flags, Mode::empty())?);
    if create {
        match mkdirat(&project, "media", Mode::RWXU) {
            Ok(()) => project.sync_all()?,
            Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(openat(project, "media", flags, Mode::empty())?.into())
}

fn open(dir: &File, file: &str) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let f = File::from(openat(dir, file, flags, Mode::empty())?);
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular audio file"));
    }
    Ok(f)
}

pub(crate) fn read(root: &Path, source: &MediaRef) -> Result<Vec<u8>, String> {
    let file = name(source)?;
    let data = directory(root, false)
        .and_then(|dir| {
            let mut bytes = Vec::new();
            open(&dir, &file)?.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .map_err(|why| format!("media/{file}: {why}"))?;
    check(source, &data)?;
    Ok(data)
}

fn publish(dir: &File, file: &str, data: &[u8]) -> io::Result<()> {
    use rustix::fs::{AtFlags, RenameFlags, renameat_with, unlinkat};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let temp = format!(
        ".import-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let mut out = File::from(openat(dir, &temp, flags, Mode::RUSR | Mode::WUSR)?);
    let result = (|| {
        out.write_all(data)?;
        out.sync_all()?;
        renameat_with(dir, &temp, dir, file, RenameFlags::NOREPLACE)?;
        dir.sync_all()
    })();
    if result.is_err() {
        let _ = unlinkat(dir, temp, AtFlags::empty());
    }
    result
}

pub(crate) fn store(root: &Path, source: &MediaRef, data: &[u8]) -> Result<(), String> {
    let file = name(source)?;
    check(source, data)?;
    let result = directory(root, true).and_then(|dir| {
        let existing = || {
            let mut input = open(&dir, &file)?;
            let mut buffer = [0; 16 * 1024];
            for chunk in data.chunks(buffer.len()) {
                let part = &mut buffer[..chunk.len()];
                input.read_exact(part)?;
                if part != chunk {
                    return Err(io::Error::other(
                        "a different file already occupies this digest",
                    ));
                }
            }
            if input.read(&mut buffer)? != 0 {
                return Err(io::Error::other("the stored audio has extra data"));
            }
            Ok(())
        };
        match existing() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            result => return result,
        }
        match publish(&dir, &file, data) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => existing(),
            result => result,
        }
    });
    result.map_err(|why| format!("media/{file}: {why}"))
}

pub(super) fn pack(root: &Path, project: &Project) -> Result<Archive, String> {
    sources(project)?
        .into_iter()
        .map(|(file, source)| {
            let encoded = if let Some(bytes) = source.pending() {
                check(source, &bytes)?;
                STANDARD.encode(&*bytes)
            } else {
                STANDARD.encode(read(root, source)?)
            };
            Ok((file, encoded))
        })
        .collect()
}

#[derive(Default, Debug, PartialEq)]
pub(super) struct Sources(BTreeMap<String, Vec<u8>>);

impl Sources {
    pub fn unpack(project: &Project, mut archive: Archive) -> Result<Self, String> {
        let mut files = BTreeMap::new();
        for (file, source) in sources(project)? {
            let encoded = archive
                .remove(&file)
                .ok_or_else(|| format!("missing media/{file}"))?;
            let data = STANDARD
                .decode(encoded)
                .map_err(|e| format!("media/{file}: {e}"))?;
            check(source, &data)?;
            files.insert(file, data);
        }
        if !archive.is_empty() {
            return Err("unexpected audio files in the project".into());
        }
        Ok(Self(files))
    }

    pub fn install(self, root: &Path, project: &Project) -> Result<(), String> {
        for (file, source) in sources(project)? {
            let bytes = self
                .0
                .get(&file)
                .ok_or_else(|| format!("missing media/{file}"))?;
            store(root, source, bytes)?;
        }
        Ok(())
    }
}
