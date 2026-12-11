//! Musical time remaining before a published change lands.

/// Round a partial beat up so that a pending change never reads "in 0 beats".
pub(super) fn countdown(ticks: u64, bar: u32, numerator: u8) -> String {
    let beats_per_bar = u64::from(numerator.max(1));
    let beat = u64::from(bar) / beats_per_bar;
    let beats = ticks.div_ceil(beat);
    let (n, unit) = if beats.is_multiple_of(beats_per_bar) {
        (beats / beats_per_bar, "bar")
    } else {
        (beats, "beat")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_uses_the_meters_beat_and_keeps_the_final_beat_visible() {
        let bar = crate::model::bar_ticks(6, 8);
        for (ticks, expected) in [
            (1, "1 beat"),
            (481, "2 beats"),
            (2880, "1 bar"),
            (5760, "2 bars"),
        ] {
            assert_eq!(countdown(ticks, bar, 6), expected);
        }
    }
}
