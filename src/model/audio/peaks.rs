//! Exact stereo waveform summaries, built while loading the media.
use std::ops::Range;

// Each level covers twice as much audio as the one below it. Only complete
// blocks are stored, so a short tail never changes the height of a neighbour.
const BLOCK: usize = 64;
type Extrema = [[f32; 2]; 2];

#[derive(Clone, Debug, Default)]
pub struct Peaks {
    levels: Vec<Vec<Extrema>>,
}

fn merge(mut a: Extrema, b: Extrema) -> Extrema {
    for (out, [lo, hi]) in a.iter_mut().zip(b) {
        out[0] = out[0].min(lo);
        out[1] = out[1].max(hi);
    }
    a
}

fn point([l, r]: [f32; 2]) -> Extrema {
    [[l, l], [r, r]]
}

impl Peaks {
    pub fn new(samples: &[[f32; 2]]) -> Self {
        let mut level: Vec<_> = samples
            .as_chunks::<BLOCK>()
            .0
            .iter()
            .map(|block| block.iter().copied().map(point).reduce(merge).unwrap())
            .collect();
        let mut levels = Vec::new();
        while !level.is_empty() {
            let next = level
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[a, b]| merge(a, b))
                .collect();
            levels.push(level);
            level = next;
        }
        Self { levels }
    }

    /// Left and right [minimum, maximum] in decoded frames of the same PCM.
    pub fn range(&self, samples: &[[f32; 2]], frames: Range<usize>) -> Extrema {
        let end = frames.end.min(samples.len());
        let mut at = frames.start;
        if at >= end {
            return [[0.; 2]; 2];
        }
        let mut result = [[f32::INFINITY, f32::NEG_INFINITY]; 2];
        while at < end {
            let available = (end - at) / BLOCK;
            if available == 0 || !at.is_multiple_of(BLOCK) {
                result = merge(result, point(samples[at]));
                at += 1;
                continue;
            }
            // Largest aligned cached interval wholly inside this pixel.
            let index = at / BLOCK;
            let level = index.trailing_zeros().min(available.ilog2());
            result = merge(result, self.levels[level as usize][index >> level]);
            at += BLOCK << level;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveform_pixels_match_both_channels_without_borrowing_an_adjacent_peak() {
        let samples: Vec<_> = (0..4099)
            .map(|i| [1. + (i % 233) as f32, -1. - (i % 137) as f32])
            .collect();
        let peaks = Peaks::new(&samples);
        for start in [0, 1, 63, 64, 65, 127, 128, 512, 3983, 4096, 4099] {
            for len in [0, 1, 2, 63, 64, 65, 127, 128, 129, 256, 511, 4099] {
                let end = (start + len).min(samples.len());
                let expected = samples[start..end]
                    .iter()
                    .copied()
                    .map(point)
                    .reduce(merge)
                    .unwrap_or_default();
                assert_eq!(peaks.range(&samples, start..start + len), expected);
            }
        }
        assert_eq!(peaks.range(&samples, 0..2), [[1., 2.], [-2., -1.]]);
        assert_eq!(Peaks::new(&[]).range(&[], 0..1), [[0.; 2]; 2]);
    }
}
