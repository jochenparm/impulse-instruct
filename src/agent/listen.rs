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

/// What was measured in what was heard.
struct Measured {
    peak_db: f32,
    average_db: f32,
    /// The level below 80 Hz, to 250 Hz, to 4 kHz and above, in dBFS.
    bands: [f32; 4],
    correlation: f32,
    balance: f32,
    /// The lowest strong pitch in Hz.
    lowest: Option<f32>,
    triad: Option<String>,
    onsets: usize,
    /// The share of the time that something sounded.
    sounding: f32,
}

/// Measure `heard`; `None` when it is silence.
fn measure(heard: &Listened) -> Option<Measured> {
    let rate = heard.sample_rate as f32;
    let both: Vec<f32> = heard.frames.iter().flatten().copied().collect();
    let peak = both.iter().fold(0.0f32, |max, s| max.max(s.abs()));
    let peak_db = 20.0 * peak.max(1e-9).log10();
    if peak_db < SILENT_DB {
        return None;
    }
    let mean_square = both.iter().map(|s| s * s).sum::<f32>() / both.len() as f32;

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
    let (correlation, balance) = stereo_correlation(&both);
    let levels = steps(&both, rate);

    let peaks = peaks(&power, bin_hz);
    let strongest = peaks.iter().map(|p| p.1).fold(0.0f32, f32::max);
    let lowest = peaks
        .iter()
        .find(|(hz, energy)| (30.0..2000.0).contains(hz) && *energy >= strongest / 16.0)
        .map(|(hz, _)| *hz);
    let mut chroma = [0.0f32; 12];
    for (hz, energy) in peaks.iter().filter(|p| (100.0..4000.0).contains(&p.0)) {
        chroma[hz_to_midi(*hz).round() as usize % 12] += energy.sqrt();
    }
    let top = chroma.iter().copied().fold(0.0f32, f32::max);
    chroma.iter_mut().for_each(|c| *c /= top.max(1e-12));
    let triad = detect_chord(&chroma).and_then(|(root, kind, fit)| {
        let (third, name) = match kind {
            ChordKind::Major => (4, "major"),
            ChordKind::Minor => (3, "minor"),
        };
        let tones: f32 = [0, third, 7]
            .iter()
            .map(|step| chroma[(root as usize + step) % 12])
            .sum();
        let named = fit >= TRIAD_FIT && tones >= TRIAD_SHARE * chroma.iter().sum::<f32>();
        named.then(|| format!("{} {name}", PITCH_CLASS_NAMES[root as usize]))
    });
    Some(Measured {
        peak_db,
        average_db: db(mean_square),
        bands: bands.map(db),
        correlation,
        balance,
        lowest,
        triad,
        onsets: onsets(&levels),
        sounding: sounding(&levels),
    })
}

/// What `heard` at `point` sounds like.  `bar_seconds` is the length of a
/// bar at the project's tempo.
pub fn report(point: &str, heard: &Listened, bar_seconds: f32) -> String {
    let seconds = heard.frames.len() as f32 / heard.sample_rate as f32;
    let head = format!(
        "{point}, the last {seconds:.1} s ({:.1} bars)",
        seconds / bar_seconds
    );
    let Some(heard) = measure(heard) else {
        return format!("{head}: silence. Nothing sounded here.");
    };
    let mut out = format!(
        "{head}:\nLevel: peak {:.1} dBFS, average {:.1} dBFS{}.\n",
        heard.peak_db,
        heard.average_db,
        if heard.peak_db > -1.0 {
            " (at full scale: it clips or the limiter is working)"
        } else {
            ""
        },
    );
    let [sub, low, mid, high] = heard.bands;
    out += &format!(
        "Bands, average dBFS: below 80 Hz {sub:.0}, 80 to 250 Hz {low:.0}, 250 Hz to 4 kHz \
         {mid:.0}, above 4 kHz {high:.0}.\n"
    );
    out += &format!("Stereo: {}.\n", stereo(heard.correlation, heard.balance));
    if let Some(hz) = heard.lowest {
        let note = hz_to_midi(hz).round().clamp(0.0, 127.0) as u8;
        out += &format!("Lowest strong pitch: {} ({hz:.0} Hz).\n", note_name(note));
    }
    if let Some(triad) = &heard.triad {
        out += &format!("Closest triad: {triad}.\n");
    }
    let per_bar = heard.onsets as f32 / seconds * bar_seconds;
    out += &format!("Rhythm: about {per_bar:.0} onsets per bar.\n");
    out
}

/// A few words for a sound heard on its own: how low it sits, how bright it
/// is, whether it rings or stops, how wide it is.  Empty for silence.
pub fn tags(heard: &Listened) -> Vec<String> {
    let Some(heard) = measure(heard) else {
        return Vec::new();
    };
    let mut tags = Vec::new();
    tags.extend(heard.lowest.map(|hz| match hz {
        hz if hz < 60.0 => "sub",
        hz if hz < 250.0 => "low",
        hz if hz < 1000.0 => "mid",
        _ => "high",
    }));
    let loudest = heard.bands.iter().copied().fold(f32::MIN, f32::max);
    match heard.bands[3] {
        high if high > loudest - 12.0 => tags.push("bright"),
        high if high < loudest - 30.0 => tags.push("dark"),
        _ => {}
    }
    match heard.sounding {
        share if share > 0.8 => tags.push("sustained"),
        share if share < 0.4 => tags.push("short"),
        _ => {}
    }
    match heard.correlation {
        _ if heard.balance.abs() > 0.9 => {}
        c if c > 0.95 => tags.push("mono"),
        c if c < 0.5 => tags.push("wide"),
        _ => {}
    }
    tags.into_iter().map(String::from).collect()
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

/// The level of both channels in steps of 50 ms.
fn steps(interleaved: &[f32], rate: f32) -> Vec<f32> {
    let step = 2 * ((rate * 0.05) as usize).max(1);
    interleaved
        .chunks(step)
        .map(|chunk| (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt())
        .collect()
}

/// Sudden rises in level: steps at least twice as loud as the one before.
/// What already sounds when listening starts is not counted.
fn onsets(levels: &[f32]) -> usize {
    levels
        .windows(2)
        .filter(|pair| pair[1] > pair[0] * 2.0 && pair[1] > 0.01)
        .count()
}

/// The share of the steps within 20 dB of the loudest one.
fn sounding(levels: &[f32]) -> f32 {
    let loudest = levels.iter().copied().fold(0.0f32, f32::max);
    let on = levels
        .iter()
        .filter(|level| **level > loudest * 0.1)
        .count();
    on as f32 / levels.len().max(1) as f32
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
