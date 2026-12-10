//! What an agent hears: the last seconds of a point of the mix, in numbers.
//!
//! An agent gets no audio.  [`report`] turns what the engine kept
//! ([`Listened`]) into a few lines it can reason about: how loud, where the
//! energy sits, how wide, how low, which chord, how busy.  Pure.
use std::f32::consts::TAU;

use rustfft::{FftPlanner, num_complex::Complex};

use crate::audio::analysis::{ChordKind, PITCH_CLASS_NAMES, detect_chord, stereo_correlation};
use crate::audio::hz_to_midi;
use crate::command::digest::note_name;
use crate::engine::supervisor::Listened;

/// A peak below this is silence.
const SILENT_DB: f32 = -70.0;
/// Samples per spectrum: bins 6 Hz apart at 48 kHz, enough to tell low notes
/// apart and to keep one band's sound out of the next.
const SPAN: usize = 8192;
/// Where one band ends and the next begins, in Hz.
const EDGES: [f32; 3] = [80.0, 250.0, 4000.0];
/// How strong each tone of a triad must be next to the strongest pitch
/// class, and how much of all that sounds the triad must be, to be named.
const TRIAD_FIT: f32 = 0.6;
const TRIAD_SHARE: f32 = 0.75;

/// What `heard` at `point` sounds like.  `bar_seconds` is the length of a
/// bar at the project's tempo.
pub fn report(point: &str, heard: &Listened, bar_seconds: f32) -> String {
    let rate = heard.sample_rate as f32;
    let seconds = heard.frames.len() as f32 / rate;
    let head = format!(
        "{point}, the last {seconds:.1} s ({:.1} bars)",
        seconds / bar_seconds
    );
    let both: Vec<f32> = heard.frames.iter().flatten().copied().collect();
    let peak = both.iter().fold(0.0f32, |max, s| max.max(s.abs()));
    let peak_db = 20.0 * peak.max(1e-9).log10();
    if peak_db < SILENT_DB {
        return format!("{head}: silence. Nothing sounded here.");
    }
    let mean_square = both.iter().map(|s| s * s).sum::<f32>() / both.len() as f32;
    let mut out = format!(
        "{head}:\nLevel: peak {peak_db:.1} dBFS, average {:.1} dBFS{}.\n",
        db(mean_square),
        if peak_db > -1.0 {
            " (at full scale: it clips or the limiter is working)"
        } else {
            ""
        },
    );

    // One spectrum per channel, so sound that is out of phase still counts.
    let channel = |side: usize| -> Vec<f32> { heard.frames.iter().map(|f| f[side]).collect() };
    let (mut power, bin_hz) = spectrum(&channel(0), rate);
    for (sum, right) in power.iter_mut().zip(spectrum(&channel(1), rate).0) {
        *sum = (*sum + right) / 2.0;
    }
    let mut bands = [0.0f32; 4];
    for (bin, energy) in power.iter().enumerate().skip(1) {
        let hz = bin as f32 * bin_hz;
        bands[EDGES.iter().filter(|edge| hz >= **edge).count()] += energy;
    }
    let [sub, low, mid, high] = bands.map(db);
    out += &format!(
        "Bands, average dBFS: below 80 Hz {sub:.0}, 80 to 250 Hz {low:.0}, 250 Hz to 4 kHz \
         {mid:.0}, above 4 kHz {high:.0}.\n"
    );
    let (correlation, balance) = stereo_correlation(&both);
    out += &format!("Stereo: {}.\n", stereo(correlation, balance));

    let peaks = peaks(&power, bin_hz);
    let strongest = peaks.iter().map(|p| p.1).fold(0.0f32, f32::max);
    let lowest = peaks
        .iter()
        .find(|(hz, energy)| (30.0..2000.0).contains(hz) && *energy >= strongest / 16.0);
    if let Some((hz, _)) = lowest {
        let note = hz_to_midi(*hz).round().clamp(0.0, 127.0) as u8;
        out += &format!("Lowest strong pitch: {} ({hz:.0} Hz).\n", note_name(note));
    }
    let mut chroma = [0.0f32; 12];
    for (hz, energy) in peaks.iter().filter(|p| (100.0..4000.0).contains(&p.0)) {
        chroma[hz_to_midi(*hz).round() as usize % 12] += energy.sqrt();
    }
    let top = chroma.iter().copied().fold(0.0f32, f32::max);
    chroma.iter_mut().for_each(|c| *c /= top.max(1e-12));
    if let Some((root, kind, fit)) = detect_chord(&chroma) {
        let (third, name) = match kind {
            ChordKind::Major => (4, "major"),
            ChordKind::Minor => (3, "minor"),
        };
        let tones: f32 = [0, third, 7]
            .iter()
            .map(|step| chroma[(root as usize + step) % 12])
            .sum();
        if fit >= TRIAD_FIT && tones >= TRIAD_SHARE * chroma.iter().sum::<f32>() {
            out += &format!(
                "Closest triad: {} {name}.\n",
                PITCH_CLASS_NAMES[root as usize]
            );
        }
    }
    let per_bar = onsets(&both, rate) as f32 / seconds * bar_seconds;
    out += &format!("Rhythm: about {per_bar:.0} onsets per bar.\n");
    out
}

fn db(mean_square: f32) -> f32 {
    10.0 * mean_square.max(1e-12).log10()
}

/// The average power spectrum of one channel: the mean square that falls
/// into each bin, and how many Hz the bins are apart.
fn spectrum(samples: &[f32], rate: f32) -> (Vec<f32>, f32) {
    let n = SPAN.min(samples.len()).max(1);
    let window: Vec<f32> = (0..n)
        .map(|i| 0.5 - 0.5 * (TAU * i as f32 / n as f32).cos())
        .collect();
    let gain = (window.iter().map(|w| w * w).sum::<f32>() * n as f32).max(f32::MIN_POSITIVE);
    let fft = FftPlanner::<f32>::new().plan_fft_forward(n);
    let mut buffer = vec![Complex::default(); n];
    let mut power = vec![0.0f32; n / 2 + 1];
    let starts: Vec<usize> = (0..=samples.len().saturating_sub(n))
        .step_by((n / 2).max(1))
        .collect();
    let spans = starts.len() as f32;
    for start in starts {
        let span = samples.get(start..start + n).unwrap_or_default();
        for (slot, (sample, weight)) in buffer.iter_mut().zip(span.iter().zip(&window)) {
            *slot = Complex::new(sample * weight, 0.0);
        }
        fft.process(&mut buffer);
        // Twice: the mirrored upper half of the transform holds the other half.
        for (sum, bin) in power.iter_mut().zip(&buffer) {
            *sum += 2.0 * bin.norm_sqr() / gain / spans;
        }
    }
    (power, rate / n as f32)
}

/// The peaks of a power spectrum within 40 dB of the strongest, lowest
/// first: where each is in Hz, and its power.
fn peaks(power: &[f32], bin_hz: f32) -> Vec<(f32, f32)> {
    let top = power.iter().skip(1).copied().fold(0.0f32, f32::max);
    (2..power.len().saturating_sub(1))
        .filter(|&k| power[k] > power[k - 1] && power[k] >= power[k + 1] && power[k] >= top * 1e-4)
        .map(|k| {
            // A parabola through the three bins finds the frequency between them.
            let [a, b, c] = [power[k - 1], power[k], power[k + 1]].map(|p| p.max(1e-30).ln());
            let shift = 0.5 * (a - c) / (a - 2.0 * b + c);
            ((k as f32 + shift) * bin_hz, power[k])
        })
        .collect()
}

/// Sudden rises in level: steps of 50 ms at least twice as loud as the one
/// before.  What already sounds when listening starts is not counted.
fn onsets(interleaved: &[f32], rate: f32) -> usize {
    let mut before = f32::MAX;
    let step = 2 * ((rate * 0.05) as usize).max(1);
    interleaved
        .chunks(step)
        .filter(|chunk| {
            let now = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
            let rose = now > before * 2.0 && now > 0.01;
            before = now;
            rose
        })
        .count()
}

fn stereo(correlation: f32, balance: f32) -> String {
    let side = if balance < 0.0 { "left" } else { "right" };
    if balance.abs() > 0.9 {
        return format!("only on the {side}");
    }
    let width = match correlation {
        c if c > 0.95 => "mono",
        c if c > 0.5 => "narrow",
        c if c > -0.2 => "wide",
        _ => "out of phase (it thins out or vanishes in mono)",
    };
    match balance.abs() {
        b if b > 0.1 => format!("{width}, {:.0} % to the {side}", b * 100.0),
        _ => format!("{width}, centred"),
    }
}
