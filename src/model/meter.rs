//! The song's bars: the project's time signature from bar 1, and each meter
//! change from its bar on. Every bar computation from ticks goes through
//! [`Meter`]; nothing else assumes one bar length.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{PPQ, bar_ticks};

/// A time signature from a bar of the song on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeterChange {
    /// The bar it starts, counted from 1 (bar 1 has the project's time
    /// signature): of the song chain, or of the timeline while it plays.
    pub bar: u32,
    pub num: u8,
    pub den: u8,
}

/// Bars in ticks. Bar 1 (index 0) starts at `start` in `num/den`, each of
/// `changes` (in order of their bars) from its bar on; before `start` the
/// bars are `num/den` from tick 0. Bar indices here count from 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meter<'a> {
    pub num: u8,
    pub den: u8,
    pub changes: &'a [MeterChange],
    pub start: u64,
}

/// One stretch of bars of one signature: its first bar (from the song's
/// start), the tick it starts on (likewise) and its bar's length.
struct Stretch {
    bar: u64,
    tick: u64,
    len: u64,
    num: u8,
    den: u8,
}

impl Meter<'_> {
    /// The stretch the first `before` refuses to pass: given a change's bar
    /// and tick (from the song's start), whether the query lies before it.
    fn stretch(self, before: impl Fn(u64, u64) -> bool) -> Stretch {
        let len = |num, den| u64::from(bar_ticks(num, den));
        let mut at = Stretch {
            bar: 0,
            tick: 0,
            len: len(self.num, self.den),
            num: self.num,
            den: self.den,
        };
        for c in self.changes {
            let bar = u64::from(c.bar.max(1) - 1);
            let tick = at.tick + bar.saturating_sub(at.bar) * at.len;
            if before(bar, tick) {
                break;
            }
            at = Stretch {
                bar: bar.max(at.bar),
                tick,
                len: len(c.num, c.den),
                num: c.num,
                den: c.den,
            };
        }
        at
    }

    /// Bars before the song's first: those of `num/den` from tick 0, the
    /// last cut short where the song starts.
    fn lead(self) -> (u64, u64) {
        let first = u64::from(bar_ticks(self.num, self.den));
        (self.start.div_ceil(first), first)
    }

    /// The bar (from 0) `tick` lies in.
    pub fn bar_of(self, tick: u64) -> u64 {
        let (lead, first) = self.lead();
        let Some(tick) = tick.checked_sub(self.start) else {
            return tick / first;
        };
        let at = self.stretch(|_, from| tick < from);
        lead + at.bar + (tick - at.tick) / at.len
    }

    /// The tick bar `bar` (from 0) starts on.
    pub fn tick_of_bar(self, bar: u64) -> u64 {
        let (lead, first) = self.lead();
        let Some(bar) = bar.checked_sub(lead) else {
            return bar * first;
        };
        let at = self.stretch(|from, _| bar < from);
        self.start + at.tick + (bar - at.bar) * at.len
    }

    /// The tick the bar `tick` lies in starts on.
    pub fn bar_start(self, tick: u64) -> u64 {
        self.tick_of_bar(self.bar_of(tick))
    }

    /// The first bar line strictly after `tick` (0 before the song).
    pub fn next_bar(self, tick: f64) -> u64 {
        if tick < 0.0 {
            return 0;
        }
        self.tick_of_bar(self.bar_of(tick.floor() as u64) + 1)
    }

    /// Ticks in bar `bar` (from 0).
    pub fn ticks_per_bar(self, bar: u64) -> u64 {
        self.tick_of_bar(bar + 1) - self.tick_of_bar(bar)
    }

    /// The time signature of the bar `tick` lies in.
    pub fn signature_at(self, tick: u64) -> (u8, u8) {
        match tick.checked_sub(self.start) {
            Some(tick) => {
                let at = self.stretch(|_, from| tick < from);
                (at.num, at.den)
            }
            None => (self.num, self.den),
        }
    }

    /// "bar.beat.tick", from 1.1.000: beats are quarter notes.
    pub fn position(self, tick: u64) -> String {
        let bar = self.bar_of(tick);
        let in_bar = tick - self.tick_of_bar(bar);
        let beat = in_bar / u64::from(PPQ) + 1;
        format!("{}.{beat}.{:03}", bar + 1, in_bar % u64::from(PPQ))
    }
}
