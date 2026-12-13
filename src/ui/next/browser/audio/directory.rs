//! Probe headers on the file worker. Only preview and import decode samples.
use crate::projects::media::Prepared;
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use symphonia::core::{
    formats::{TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::StandardTag,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Source {
    pub path: PathBuf,
    stamp: (u64, u64, u64, i64, i64),
}

fn stamp(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

impl Source {
    fn open(path: &Path) -> Result<File, String> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)
            .map_err(|why| why.to_string())?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("Choose a regular audio file".into());
        }
        Ok(file)
    }

    pub fn read(&self, rate: u32) -> Result<Prepared, String> {
        let mut file = Self::open(&self.path)?;
        let check = |file: &File| {
            if file.metadata().is_ok_and(|m| stamp(&m) == self.stamp) {
                Ok(())
            } else {
                Err("File changed. Refresh the folder and choose it again.")
            }
        };
        check(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|why| why.to_string())?;
        check(&file)?;
        Prepared::from_bytes(bytes, rate)
    }
}

pub(super) struct Entry {
    pub source: Source,
    pub name: String,
    pub detail: Option<String>,
}

fn describe(path: &Path) -> Option<String> {
    let file = Source::open(path).ok()?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), stream, Default::default(), Default::default())
        .ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let rate = track
        .codec_params
        .as_ref()?
        .audio()?
        .sample_rate
        .filter(|r| *r > 0)?;
    let khz = format!("{} kHz", f64::from(rate) / 1000.);
    let Some(frames) = track.num_frames else {
        return Some(khz);
    };
    let seconds = frames as f64 / f64::from(rate);
    let bpm = format.metadata().skip_to_latest().and_then(|rev| {
        rev.media.tags.iter().find_map(|tag| match tag.std {
            Some(StandardTag::Bpm(n)) if n > 0 => Some(n),
            _ => None,
        })
    });
    let time = match bpm {
        Some(n) => format!("{:.1} bars at {n} BPM", seconds * n as f64 / 240.0),
        None => format!("{seconds:.2} s"),
    };
    Some(format!("{khz} · {time}"))
}

pub(super) struct Directory {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
}

impl Directory {
    pub fn read(path: PathBuf) -> Result<Self, String> {
        let mut entries = vec![];
        for file in path.read_dir().map_err(|why| why.to_string())?.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = file.metadata() else { continue };
            let path = file.path();
            let detail = if meta.is_dir() {
                None
            } else if meta.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        ["wav", "wave", "aif", "aiff", "aifc", "flac"]
                            .iter()
                            .any(|e| ext.eq_ignore_ascii_case(e))
                    })
            {
                Some(describe(&path).unwrap_or_else(|| "Unreadable audio".into()))
            } else {
                continue;
            };
            entries.push(Entry {
                source: Source {
                    path,
                    stamp: stamp(&meta),
                },
                name,
                detail,
            });
        }
        entries.sort_by_cached_key(|e| (e.detail.is_some(), e.name.to_lowercase()));
        Ok(Self { path, entries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn listing_reads_headers_and_never_opens_a_substituted_recording() {
        let folder = std::env::temp_dir().join(format!("km-audio-rows-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        fs::create_dir(folder.join("Keys")).unwrap();
        fs::write(folder.join("ignore.mid"), "not audio").unwrap();
        let file = folder.join("Bass.WAV");
        let bytes = crate::audio::capture::wav(&crate::audio::capture::Recording {
            sample_rate: 48_000,
            samples: vec![0.5, -0.5],
        });
        fs::write(&file, &bytes).unwrap();
        let listing = Directory::read(folder.clone()).unwrap();
        let [first, second] = &listing.entries[..] else {
            panic!("expected folder and recording")
        };
        assert_eq!(first.name, "Keys");
        assert_eq!(second.name, "Bass.WAV");
        assert_eq!(second.detail.as_deref(), Some("48 kHz · 0.00 s"));
        assert!(second.source.read(48000).is_ok());
        fs::rename(&file, folder.join("old.wav")).unwrap();
        fs::write(&file, &bytes).unwrap();
        assert!(
            second
                .source
                .read(48000)
                .is_err_and(|e| e.contains("changed"))
        );
        fs::remove_dir_all(&folder).unwrap();
    }
}
