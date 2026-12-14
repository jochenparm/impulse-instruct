//! Decode and resample on the file or bounce worker. All placements of one
//! source share its PCM, including the waveform indices.
use crate::model::{
    Project,
    audio::{MediaRef, Pcm},
};
use rubato::{Fft, FixedSync, Resampler, audioadapter_buffers::direct::InterleavedSlice};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use symphonia::core::{
    formats::{TrackType, probe::Hint},
    io::MediaSourceStream,
};

fn extension(bytes: &[u8]) -> Result<&'static str, String> {
    match (bytes.get(..4), bytes.get(8..12)) {
        (Some(b"RIFF" | b"RF64"), Some(b"WAVE")) => Ok("wav"),
        (Some(b"FORM"), Some(b"AIFF" | b"AIFC")) => Ok("aiff"),
        (Some(b"fLaC"), _) => Ok("flac"),
        _ => Err("choose a WAV, AIFF or FLAC audio file".into()),
    }
}

fn decode(data: impl AsRef<[u8]> + Send + Sync + 'static) -> anyhow::Result<(u8, Pcm)> {
    let input = MediaSourceStream::new(Box::new(Cursor::new(data)), Default::default());
    let mut format = symphonia::default::get_probe().probe(
        &Hint::new(),
        input,
        Default::default(),
        Default::default(),
    )?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow::anyhow!("no audio track"))?;
    let id = track.id;
    let track_frames = track.num_frames;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|codec| codec.audio())
        .ok_or_else(|| anyhow::anyhow!("missing audio format"))?;
    let rate = params.sample_rate.unwrap_or(0);
    let channels = params
        .channels
        .as_ref()
        .map_or(0, |channels| channels.count());
    anyhow::ensure!((1..=2).contains(&channels), "choose mono or stereo audio");
    anyhow::ensure!(
        (1_000..=768_000).contains(&rate),
        "unsupported sample rate of {rate} Hz"
    );
    let mut decoder =
        symphonia::default::get_codecs().make_audio_decoder(params, &Default::default())?;
    let mut samples = Vec::new();
    let mut scratch = Vec::<f32>::new();
    while let Some(packet) = format.next_packet()? {
        if packet.track_id != id {
            continue;
        }
        let block = decoder.decode(&packet)?;
        anyhow::ensure!(
            block.spec().rate() == rate && block.spec().channels().count() == channels,
            "audio format changes within the file"
        );
        scratch.resize(block.samples_interleaved(), 0.);
        block.copy_to_slice_interleaved(&mut scratch);
        anyhow::ensure!(
            scratch.iter().all(|v| v.is_finite()),
            "non-finite sample in audio file"
        );
        samples.try_reserve(block.frames())?;
        if channels == 1 {
            samples.extend(scratch.iter().map(|&v| [v; 2]));
        } else {
            samples.extend_from_slice(scratch.as_chunks::<2>().0);
        }
    }
    anyhow::ensure!(!samples.is_empty(), "the audio file contains no samples");
    if let Some(frames) = track_frames {
        anyhow::ensure!(samples.len() as u64 == frames, "incomplete audio file");
    }
    Ok((channels as u8, Pcm::new(rate, samples)))
}

fn converted(source: &MediaRef, pcm: &Arc<Pcm>, rate: u32) -> Result<Arc<Pcm>, String> {
    if pcm.sample_rate == rate {
        return Ok(pcm.clone());
    }
    // Always use the native recording, including when a bounce rate differs
    // from the device and the device already required conversion.
    let native = pcm.original.as_ref().unwrap_or(pcm);
    if native.sample_rate == rate {
        return Ok(native.clone());
    }
    if !(1_000..=768_000).contains(&rate) {
        return Err(format!("unsupported output sample rate of {rate} Hz"));
    }
    let frames = native.samples.len();
    let input = InterleavedSlice::new(native.samples.as_flattened(), 2, frames)
        .map_err(|why| why.to_string())?;
    let mut fft = Fft::<f32>::new(
        native.sample_rate as usize,
        rate as usize,
        1024,
        2,
        FixedSync::Input,
    )
    .map_err(|why| why.to_string())?;
    let result = fft
        .process_all(&input, frames, None)
        .map_err(|why| why.to_string())?
        .take_data();
    let count = source.at_rate(source.frames, rate);
    let mut samples = result.as_chunks::<2>().0.to_vec();
    samples.resize(count, [0.; 2]);
    Ok(Arc::new(Pcm::converted(rate, samples, native.clone())))
}

pub(crate) fn prepare(
    data: impl AsRef<[u8]> + Send + Sync + 'static,
    rate: u32,
) -> Result<MediaRef, String> {
    let ext = extension(data.as_ref())?.into();
    let sha256 = super::digest(data.as_ref());
    let (channels, pcm) = decode(data).map_err(|e| e.to_string())?;
    let mut source = MediaRef {
        sha256,
        ext,
        frames: pcm.samples.len() as u64,
        sample_rate: pcm.sample_rate,
        channels,
        pcm: None,
    };
    source.pcm = Some(converted(&source, &Arc::new(pcm), rate)?);
    Ok(source)
}

impl MediaRef {
    pub(crate) fn for_output(mut self, rate: u32) -> Result<Self, String> {
        let pcm = self.pcm().ok_or("missing audio recording")?;
        self.pcm = Some(converted(&self, pcm, rate)?);
        Ok(self)
    }
}

fn media_mut(project: &mut Project) -> impl Iterator<Item = &mut MediaRef> {
    project
        .tracks
        .iter_mut()
        .filter(|track| track.is_audio() || track.frozen.is_some())
        .flat_map(|track| {
            let t = Arc::make_mut(track);
            t.clips
                .iter_mut()
                .filter(|c| c.audio.is_some())
                .flat_map(|clip| Arc::make_mut(clip).recordings_mut())
                .chain(
                    t.frozen
                        .iter_mut()
                        .flat_map(|f| Arc::make_mut(f).media_mut()),
                )
        })
}

pub fn at_rate(project: &Project, rate: u32) -> Result<Project, String> {
    use std::collections::btree_map::Entry;
    let mut copy = project.clone();
    let mut done = BTreeMap::<String, Arc<Pcm>>::new();
    for source in media_mut(&mut copy) {
        let Some(pcm) = source.pcm() else { continue };
        if pcm.sample_rate == rate {
            continue;
        }
        let ready = match done.entry(super::name(source)?) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(converted(source, pcm, rate)?),
        };
        source.pcm = Some(ready.clone());
    }
    Ok(copy)
}

#[derive(Default)]
pub(in crate::projects) struct Pool {
    rate: OnceLock<u32>,
    // Hot history retains PCM. Eviction must be able to release it.
    cache: Mutex<BTreeMap<String, (MediaRef, Weak<Pcm>)>>,
}

impl Pool {
    pub fn begin_session(&self, rate: u32) {
        self.rate.get_or_init(|| rate);
        // An external edit can require reopening the same journal.
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn hydrate(&self, project: &mut Project, root: &Path) {
        let Some(&rate) = self.rate.get() else { return };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (_, entry)| entry.strong_count() > 0);
        let mut load = |source: &MediaRef| -> Result<Arc<Pcm>, String> {
            let key = super::name(source)?;
            if let Some(pcm) = cache
                .get(&key)
                .filter(|(stored, _)| stored == source)
                .and_then(|(_, data)| data.upgrade())
            {
                return Ok(pcm);
            }
            let bytes = super::read(root, source)?;
            let mut prepared = prepare(bytes, rate)?;
            if prepared != *source {
                return Err("audio properties differ from the project".into());
            }
            let pcm = prepared.pcm.take().expect("prepared above");
            cache.insert(key, (prepared, Arc::downgrade(&pcm)));
            Ok(pcm)
        };
        for source in media_mut(project) {
            source.pcm = load(source)
                .map_err(|why| log::warn!("{}: {why}", source.sha256))
                .ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    const WAVE: &str =
        "UklGRjAAAABXQVZFZm10IBAAAAABAAIARKwAABCxAgAEABAAZGF0YQwAAAAAQADAACAA4AAAABA=";

    #[test]
    fn reloading_a_source_never_keeps_the_old_recording_alive() {
        let root = crate::projects::recovery::staging_dir(&std::env::temp_dir()).unwrap();
        let data = STANDARD.decode(WAVE).unwrap();
        let loaded = prepare(data.clone(), 44100).unwrap();
        super::super::store(&root, &loaded, &data).unwrap();
        let old = Arc::downgrade(loaded.pcm().unwrap());
        let mut project =
            crate::tests::project_folder_tests::with_audio(crate::model::AudioClip::new(loaded))
                .project;
        let pool = Pool::default();
        pool.begin_session(48000);
        pool.hydrate(&mut project, &root);
        let source = &project.tracks[0].clips[0].audio.as_ref().unwrap().media;
        assert_eq!(source.pcm().unwrap().sample_rate, 48000);
        assert!(old.upgrade().is_none());
        let live = Arc::downgrade(source.pcm().unwrap());
        let held = project.clone();
        std::fs::remove_dir_all(&root).unwrap();
        pool.begin_session(48000);
        pool.hydrate(&mut project, &root);
        assert!(
            project.tracks[0].clips[0]
                .audio
                .as_ref()
                .unwrap()
                .media
                .pcm()
                .is_none()
        );
        assert!(live.upgrade().is_some());
        drop(held);
        assert!(live.upgrade().is_none());
    }

    #[test]
    fn a_subframe_recording_still_has_one_audible_frame() {
        let pcm = Arc::new(Pcm::new(192000, vec![[0.5, -0.5]]));
        let source = MediaRef {
            sha256: "1a".repeat(32),
            ext: "aiff".into(),
            frames: 1,
            sample_rate: 192000,
            channels: 2,
            pcm: Some(pcm.clone()),
        };
        let output = converted(&source, &pcm, 48000).unwrap();
        assert_eq!(source.at_rate(0, 48000)..source.at_rate(1, 48000), 0..1);
        assert_eq!(output.samples.len(), 1);
        assert!(output.samples[0][0] > 0. && output.samples[0][1] < 0.);
    }

    #[test]
    fn stereo_source_frames_survive_all_three_containers() {
        // The same three signed 16-bit stereo frames, in file order.
        for (ext, file) in [
            ("wav", WAVE),
            (
                "aiff",
                "Rk9STQAAAFxBSUZGQ09NVAAAABoAAedEwcMAAAAQUHJvY2Vzc2VkIGJ5IFNvWENPTU0AAAASAAIAAAADABBADqxEAAAAAAAAU1NORAAAABQAAAAAAAAAAEAAwAAgAOAAAAAQAA==",
            ),
            (
                "flac",
                "ZkxhQwAAACIQABAAAAARAAARCsRC8AAAAAODdoh5zWjpnfe0JoxBQ9NuhAAAKCAAAAByZWZlcmVuY2UgbGliRkxBQyAxLjMuMyAyMDE5MDgwNAAAAAD/+GkYAAKxAwAKIAwAc4QYSA==",
            ),
        ] {
            let bytes = STANDARD.decode(file).unwrap();
            let source = prepare(bytes.clone(), 44100).unwrap();
            assert_eq!(source.ext, ext);
            assert_eq!(
                (source.sample_rate, source.channels, source.frames),
                (44100, 2, 3)
            );
            let original = source.pcm().unwrap();
            assert_eq!(
                original.samples,
                [[0.5, -0.5], [0.25, -0.25], [0., 0.125]],
                "{ext}"
            );
            let device = converted(&source, original, 48000).unwrap();
            assert_eq!(device.samples.len(), 3);
            assert!(Arc::ptr_eq(
                &converted(&source, &device, 44100).unwrap(),
                original
            ));
            assert!(
                prepare(bytes[..bytes.len() - 5].to_vec(), 44100).is_err(),
                "{ext}"
            );
        }
    }

    #[test]
    fn conversion_preserves_the_native_length_and_pitch_and_removes_filter_delay() {
        let samples: Vec<_> = (0..4410)
            .map(|i| {
                let value = (std::f32::consts::TAU * 440.0 * i as f32 / 44100.).sin();
                [value, -value]
            })
            .collect();
        let original = Arc::new(Pcm::new(44100, samples));
        let source = MediaRef {
            sha256: "1a".repeat(32),
            ext: "aiff".into(),
            frames: 4410,
            sample_rate: 44100,
            channels: 2,
            pcm: Some(original.clone()),
        };
        let device = converted(&source, &original, 48000).unwrap();
        assert_eq!(device.samples.len(), 4800);
        let bounce = converted(&source, &device, 96000).unwrap();
        assert_eq!(bounce.samples.len(), 9600);
        assert!(Arc::ptr_eq(bounce.original.as_ref().unwrap(), &original));
        for (i, &[left, right]) in bounce.samples.iter().enumerate().take(9000).skip(600) {
            let target = (std::f32::consts::TAU * 440.0 * i as f32 / 96000.).sin();
            assert!((target - left).abs() < 0.0001 && (target + right).abs() < 0.0001);
        }
    }
}
