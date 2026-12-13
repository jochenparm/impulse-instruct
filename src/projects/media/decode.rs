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

fn decode(data: Vec<u8>) -> anyhow::Result<(u8, Pcm)> {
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
    let count = source.at_rate(source.frames, rate).max(1);
    let mut samples = result.as_chunks::<2>().0.to_vec();
    samples.resize(count, [0.; 2]);
    let mut prepared = Pcm::new(rate, samples);
    prepared.original = Some(native.clone());
    Ok(Arc::new(prepared))
}

pub(crate) fn prepare(data: Vec<u8>, rate: u32) -> Result<MediaRef, String> {
    let ext = extension(&data)?.into();
    let sha256 = super::digest(&data);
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

fn apply(
    project: &mut Project,
    mut prepare: impl FnMut(&MediaRef) -> Result<Option<Arc<Pcm>>, String>,
) -> Result<(), String> {
    for track in &mut project.tracks {
        if !track.is_audio() {
            continue;
        }
        for clip in &mut Arc::make_mut(track).clips {
            let Some(audio) = &mut Arc::make_mut(clip).audio else {
                continue;
            };
            let pcm = prepare(&audio.media)?;
            Arc::make_mut(audio).media.pcm = pcm;
        }
    }
    Ok(())
}

pub fn at_rate(project: &Project, rate: u32) -> Result<Project, String> {
    let mut copy = project.clone();
    let mut done = BTreeMap::new();
    apply(&mut copy, |source| {
        let Some(pcm) = source.pcm() else {
            return Ok(None);
        };
        let key = super::name(source)?;
        if let Some(ready) = done.get(&key) {
            return Ok(Some(Arc::clone(ready)));
        }
        let ready = converted(source, pcm, rate)?;
        done.insert(key, ready.clone());
        Ok(Some(ready))
    })?;
    Ok(copy)
}

#[derive(Default)]
pub(in crate::projects) struct Pool {
    rate: OnceLock<u32>,
    // Hot history retains PCM. Eviction must be able to release it.
    cache: Mutex<BTreeMap<String, (MediaRef, Weak<Pcm>)>>,
}

impl Pool {
    pub fn set_rate(&self, rate: u32) {
        self.rate.get_or_init(|| rate);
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
            let prepared = prepare(bytes, rate)?;
            if prepared != *source {
                return Err("audio properties differ from the project".into());
            }
            let pcm = prepared.pcm.expect("prepared above");
            cache.insert(key, (source.clone(), Arc::downgrade(&pcm)));
            Ok(pcm)
        };
        let _ = apply(project, |source| {
            Ok(load(source)
                .map_err(|why| log::warn!("{}: {why}", source.sha256))
                .ok())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    #[test]
    fn stereo_source_frames_survive_all_three_containers() {
        // The same three signed 16-bit stereo frames, in file order.
        for (ext, file) in [
            (
                "wav",
                "UklGRjAAAABXQVZFZm10IBAAAAABAAIARKwAABCxAgAEABAAZGF0YQwAAAAAQADAACAA4AAAABA=",
            ),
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
