//! Musical time remaining before a published change lands.

use crate::model::{Meter, PPQ};

fn units(value: u64, unit: &str) -> String {
    format!("{value} {unit}{}", if value == 1 { "" } else { "s" })
}

/// Count complete bars on the playback grid. Partial bars at either end
/// contribute their own signature's beats, rounding the final fraction up.
pub(super) fn countdown_between(meter: Meter<'_>, now: u64, landing: u64) -> String {
    let beat = |tick| u64::from(PPQ * 4 / u32::from(meter.signature_at(tick).1));
    let first = meter.bar_of(now);
    let last = meter.bar_of(landing.max(now));
    if first == last {
        return units(landing.saturating_sub(now).div_ceil(beat(now)), "beat");
    }
    let first_end = meter.tick_of_bar(first + 1);
    let first_beats = (first_end - now).div_ceil(beat(now));
    let last_beats = (landing - meter.tick_of_bar(last)).div_ceil(beat(landing));
    let whole_first = now == meter.tick_of_bar(first);
    let bars = last - first - 1 + u64::from(whole_first);
    let beats = last_beats + if whole_first { 0 } else { first_beats };
    match (bars, beats) {
        (0, _) => units(beats, "beat"),
        (_, 0) => units(bars, "bar"),
        _ => format!("{} + {}", units(bars, "bar"), units(beats, "beat")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_uses_the_meters_beat_and_keeps_the_final_beat_visible() {
        let meter = Meter {
            num: 6,
            den: 8,
            changes: &[],
            start: 0,
            cycle: None,
        };
        for (ticks, expected) in [
            (1, "1 beat"),
            (481, "2 beats"),
            (2880, "1 bar"),
            (5760, "2 bars"),
        ] {
            assert_eq!(countdown_between(meter, 0, ticks), expected);
        }
    }
    #[test]
    fn countdown_counts_partial_bars_in_their_own_beats() {
        let meter = Meter {
            num: 4,
            den: 4,
            start: 0,
            cycle: None,
            changes: &[crate::model::MeterChange {
                bar: 2,
                num: 7,
                den: 8,
            }],
        };
        assert_eq!(countdown_between(meter, 2880, 4800), "3 beats");
        assert_eq!(countdown_between(meter, 3840, 7680), "1 bar + 1 beat");
        assert_eq!(countdown_between(meter, 1, 3840), "4 beats");
    }
}
