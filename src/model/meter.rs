//! The song's bars: the project's time signature from bar 1, and each meter
//! change from its bar on. Every bar computation from ticks goes through
//! [`Meter`]; nothing else assumes one bar length.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{PPQ, bar_ticks};

/// A time signature from a bar of the song on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct MeterChange {
    /// The bar it starts, counted from 1 (bar 1 has the project's time
    /// signature): of the song chain, or of the timeline while it plays.
    pub bar: u32,
    pub num: u8,
    pub den: u8,
}

/// Bars in ticks. Bar 1 (index 0) starts at `start` in `num/den`, each of
/// `changes` (in order of their bars) from its bar on; before `start` the
/// bars are `num/den` from tick 0. With `cycle` (made by
/// [`looped`](Self::looped) when the song is compiled), the song wraps as a
/// looped song does, and each pass has the bars of that stretch of the
/// song; a bar line falls where a pass begins. Bar indices here count from
/// 0 and run on through the passes.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct Meter<'a> {
    pub num: u8,
    pub den: u8,
    pub changes: &'a [MeterChange],
    pub start: u64,
    pub cycle: Option<Cycle>,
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

/// The passes of a looped song, worked out once: it wraps from song
/// position `to` back to `from`; the bars of the first pass (from the song's
/// start) and of each later one, and the song's bar `from` lies in.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct Cycle {
    from: u64,
    to: u64,
    first: u64,
    each: u64,
    from_bar: u64,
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

    /// The song's bar (from 0) at song position `at`.
    fn song_bar(self, at: u64) -> u64 {
        let s = self.stretch(|_, from| at < from);
        s.bar + (at - s.tick) / s.len
    }

    /// The song position song bar `bar` (from 0) starts on.
    fn song_tick(self, bar: u64) -> u64 {
        let s = self.stretch(|from, _| bar < from);
        s.tick + (bar - s.bar) * s.len
    }

    /// Bars before the song's first: those of `num/den` from tick 0, the
    /// last cut short where the song starts.
    fn lead(self) -> (u64, u64) {
        let first = u64::from(bar_ticks(self.num, self.den));
        (self.start.div_ceil(first), first)
    }

    /// These bars with the song wrapping from position `to` back to `from`
    /// (none for an empty loop).
    pub fn looped(self, from: u64, to: u64) -> Self {
        let cycle = (from < to).then(|| {
            let (last, from_bar) = (self.song_bar(to - 1), self.song_bar(from));
            Cycle {
                from,
                to,
                first: last + 1,
                each: 1 + last - from_bar,
                from_bar,
            }
        });
        Meter { cycle, ..self }
    }

    fn passes(self) -> Option<Cycle> {
        self.cycle
    }

    /// The song position at `tick` (from the song's start), wrapped into the
    /// loop, and how many passes after the first that is in (none before it).
    fn place(self, tick: u64) -> (u64, Option<u64>) {
        match self.passes() {
            Some(p) if tick >= p.to => {
                let (gone, len) = (tick - p.to, p.to - p.from);
                (p.from + gone % len, Some(gone / len))
            }
            _ => (tick, None),
        }
    }

    /// The bar (from 0) `tick` lies in.
    pub fn bar_of(self, tick: u64) -> u64 {
        let (lead, first) = self.lead();
        let Some(tick) = tick.checked_sub(self.start) else {
            return tick / first;
        };
        match (self.place(tick), self.passes()) {
            ((at, Some(pass)), Some(p)) => {
                lead + p.first + pass * p.each + self.song_bar(at) - p.from_bar
            }
            ((at, _), _) => lead + self.song_bar(at),
        }
    }

    /// The tick bar `bar` (from 0) starts on.
    pub fn tick_of_bar(self, bar: u64) -> u64 {
        let (lead, first) = self.lead();
        let Some(bar) = bar.checked_sub(lead) else {
            return bar * first;
        };
        match self.passes() {
            Some(p) if bar >= p.first => {
                let (pass, line) = ((bar - p.first) / p.each, (bar - p.first) % p.each);
                let begins = self.start + p.to + pass * (p.to - p.from);
                match line {
                    0 => begins,
                    line => begins + self.song_tick(p.from_bar + line) - p.from,
                }
            }
            _ => self.start + self.song_tick(bar),
        }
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

    /// Ticks in bar `bar` (from 0); the bar a pass ends in may be cut short.
    pub fn ticks_per_bar(self, bar: u64) -> u64 {
        self.tick_of_bar(bar + 1) - self.tick_of_bar(bar)
    }

    /// The time signature of the bar `tick` lies in.
    pub fn signature_at(self, tick: u64) -> (u8, u8) {
        match tick.checked_sub(self.start) {
            Some(tick) => {
                let at = self.place(tick).0;
                let s = self.stretch(|_, from| at < from);
                (s.num, s.den)
            }
            None => (self.num, self.den),
        }
    }

    /// The beat (from 1) of its time signature `tick` lies on in its bar; a
    /// bar cut short by a loop keeps its beats' length.
    pub fn beat_at(self, tick: u64) -> u64 {
        let (num, den) = self.signature_at(tick);
        let beat = u64::from(bar_ticks(num, den) / u32::from(num.max(1)));
        (tick - self.bar_start(tick)) / beat.max(1) + 1
    }

    /// "bar.beat.tick", from 1.1.000: beats are quarter notes.
    pub fn position(self, tick: u64) -> String {
        let bar = self.bar_of(tick);
        let in_bar = tick - self.tick_of_bar(bar);
        let beat = in_bar / u64::from(PPQ) + 1;
        format!("{}.{beat}.{:03}", bar + 1, in_bar % u64::from(PPQ))
    }
}
