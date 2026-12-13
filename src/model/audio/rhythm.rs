//! Source-frame landmarks shared by clips made from the same recording.
#[derive(Clone, Debug, Default)]
pub struct Rhythm {
    pub transients: Vec<u64>,
    pub bpm: Option<f64>,
}

impl Rhythm {
    pub(super) fn analyze(samples: &[[f32; 2]], rate: u32) -> Self {
        if rate == 0 {
            return Self::default();
        }
        let hop = (rate as usize / 200).max(1);
        let mut transients = Vec::new();
        let mut previous = [0.; 2];
        let mut envelope = 0f32;
        // A fast rise in either channel counts. First differences catch bright
        // attacks over a sustained low note without summing anti-phase channels.
        for (window, chunk) in samples.chunks(hop).enumerate() {
            let at = (window * hop) as u64;
            let mut onset = None;
            let mut peak = 0f32;
            let threshold = (envelope * 1.6).max(0.001);
            for (i, &sample) in chunk.iter().enumerate() {
                for ch in 0..2 {
                    let flux = sample[ch].abs() + 2. * (sample[ch] - previous[ch]).abs();
                    peak = peak.max(flux);
                    if flux > threshold && onset.is_none() {
                        onset = Some(at + i as u64);
                    }
                }
                previous = sample;
            }
            if let Some(frame) = onset
                && transients
                    .last()
                    .is_none_or(|&prev| frame - prev >= u64::from(rate) / 25)
            {
                transients.push(frame);
            }
            envelope = (envelope * 0.965).max(peak);
        }
        let bpm = pulse(&transients, rate);
        Self { transients, bpm }
    }
}

/// Prefer a regular quarter pulse over its half/double. An occasional missing
/// attack or eighth note can support a pulse, but cannot establish it alone.
fn pulse(hits: &[u64], rate: u32) -> Option<f64> {
    if hits.len() < 4 {
        return None;
    }
    let stride = hits.len().div_ceil(256);
    let minutes = 60. * f64::from(rate);
    let mut best = 0.;
    let mut tempo = None;
    for bpm in 60..=180 {
        let mut beats = 0.;
        let mut frames = 0.;
        let mut score = 0.;
        let mut count = 0;
        for pair in hits.windows(2).step_by(stride) {
            count += 1;
            let gap = (pair[1] - pair[0]) as f64;
            let span = gap * f64::from(bpm) / minutes;
            let steps = (span * 2.).round() * 0.5;
            if !(0.5..=4.).contains(&steps) {
                continue;
            }
            let error = (span - steps).abs();
            if error > 0.065 {
                continue;
            }
            let weight = if steps == 1. {
                1.
            } else if steps == 0.5 || steps == 2. {
                0.7
            } else {
                0.45
            };
            score += weight * (1. - error / 0.1);
            beats += steps;
            frames += gap;
        }
        let confidence = score / f64::from(count);
        if confidence > best && confidence >= 0.58 {
            best = confidence;
            tempo = Some((minutes * beats / frames * 100.).round() / 100.);
        }
    }
    tempo
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_attacks_at_multiple_rates_and_a_missing_beat() {
        for rate in [44_100, 48_000, 96_000] {
            let beat = (rate * 5 / 8) as usize;
            let mut frames = vec![[0.; 2]; beat * 8];
            let marks = [0, 1, 2, 4, 5, 6, 7].map(|i| (i * beat + 73) as u64);
            for &i in &marks {
                frames[i as usize] = [0.75, -0.75];
            }
            let analysis = Rhythm::analyze(&frames, rate);
            assert_eq!(analysis.transients, marks);
            assert_eq!(analysis.bpm, Some(96.));
        }
    }

    #[test]
    fn ignore_uncertain_or_unmetered_material() {
        let tone: Vec<_> = (0..192_000)
            .map(|i| {
                let x = (i as f32 * std::f32::consts::TAU * 330. / 48_000.).sin();
                [x, x]
            })
            .collect();
        assert_eq!(Rhythm::analyze(&tone, 48000).bpm, None);
        assert!(
            Rhythm::analyze(&vec![[0.; 2]; 192000], 48000)
                .transients
                .is_empty()
        );
        assert_eq!(pulse(&[0, 24000, 48000], 48000), None);
        assert_eq!(
            pulse(&[0, 1900, 18000, 25155, 28600, 55000, 77132, 93600], 48000),
            None
        );
    }
}
