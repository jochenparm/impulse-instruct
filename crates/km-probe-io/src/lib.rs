//! Statistics shared by the two probes, `midi-jitter` and `audio-latency`.

/// Nearest-rank percentile of an ascending slice, `p` in 0..=100. NaN when the slice is empty.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let rank = (p * sorted.len() as f64 / 100.0).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

#[cfg(test)]
mod tests {
    use super::percentile;

    #[test]
    fn percentile_is_nearest_rank() {
        let v: Vec<f64> = (1..=2000).map(f64::from).collect();
        assert_eq!(percentile(&v, 0.0), 1.0);
        assert_eq!(percentile(&v, 50.0), 1000.0);
        assert_eq!(percentile(&v, 99.0), 1980.0);
        assert_eq!(percentile(&v, 99.9), 1998.0);
        assert_eq!(percentile(&v, 100.0), 2000.0);
        assert_eq!(percentile(&[7.0], 99.9), 7.0);
        assert!(percentile(&[], 50.0).is_nan());
    }
}
