//! The song's tempo through time: steps and ramps between its changes, and
//! the real time they take, in closed form (nothing is summed, so nothing
//! drifts).
//!
//! Inside a ramp the tempo is linear in ticks, so ticks pass at a rate that
//! grows by the same amount for every tick passed: `dt/ds = r + g t`. Passing
//! `u` ticks then takes `ln(1 + g u / r) / g`, and in time `s` pass
//! `r (e^(g s) - 1) / g` ticks; with `g` 0 both are linear.

use super::{PPQ, TempoChange};

/// The tempo from a song position on: `bpm` there, changing by `slope` BPM
/// a tick until `until` (the next change; none after the last).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    pub bpm: f64,
    pub slope: f64,
    pub until: Option<f64>,
}

/// The stretch of the tempo map at song position `tick` (from 0): `changes`
/// in order of their ticks, `base` before the first. A ramped change is
/// reached on a straight line from the point before it: the change before,
/// or `base` at the song's start.
pub fn stretch_at(changes: &[TempoChange], base: f64, tick: f64) -> Stretch {
    let count = changes.partition_point(|c| f64::from(c.tick) <= tick);
    let (from, bpm) = count.checked_sub(1).map_or((0.0, base), |i| {
        (f64::from(changes[i].tick), changes[i].bpm)
    });
    let next = changes.get(count);
    let slope = match next {
        Some(n) if n.ramp && tick >= from => (n.bpm - bpm) / (f64::from(n.tick) - from),
        _ => 0.0,
    };
    Stretch {
        bpm: bpm + slope * (tick - from),
        slope,
        until: next.map(|n| f64::from(n.tick)),
    }
}

/// The tempo at song position `tick`.
pub fn tempo_at(changes: &[TempoChange], base: f64, tick: f64) -> f64 {
    stretch_at(changes, base, tick).bpm
}

/// How fast ticks pass in a unit of time (a second, a sample) where a
/// stretch is: `rate` ticks a unit there, and `growth` more for every tick
/// passed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pace {
    pub rate: f64,
    pub growth: f64,
}

impl Pace {
    /// At `bpm` changing by `slope` BPM a tick, in units of
    /// `1 / per_second` seconds: 1 for seconds, the sample rate for samples.
    pub fn new(bpm: f64, slope: f64, per_second: f64) -> Pace {
        let unit = 60.0 * per_second;
        Pace {
            rate: bpm * f64::from(PPQ) / unit,
            growth: slope * f64::from(PPQ) / unit,
        }
    }

    /// The ticks that pass in `time`.
    pub fn ticks(self, time: f64) -> f64 {
        let g = self.growth;
        if g == 0.0 {
            time * self.rate
        } else {
            self.rate * (g * time).exp_m1() / g
        }
    }

    /// The time `ticks` take to pass.
    pub fn time(self, ticks: f64) -> f64 {
        let g = self.growth;
        if g == 0.0 {
            ticks / self.rate
        } else {
            (g * ticks / self.rate).ln_1p() / g
        }
    }

    /// The pace `ticks` further on.
    pub fn after(self, ticks: f64) -> Pace {
        Pace {
            rate: self.rate + self.growth * ticks,
            ..self
        }
    }
}

/// Seconds the song takes from position `from` to `to` (none backwards).
pub fn seconds_between(changes: &[TempoChange], base: f64, from: f64, to: f64) -> f64 {
    let (mut at, mut seconds) = (from, 0.0);
    while at < to {
        let stretch = stretch_at(changes, base, at);
        let end = stretch.until.map_or(to, |until| until.min(to));
        seconds += Pace::new(stretch.bpm, stretch.slope, 1.0).time(end - at);
        at = end;
    }
    seconds
}

/// The song position `seconds` (0 or more) after position `from`.
pub fn tick_after(changes: &[TempoChange], base: f64, from: f64, seconds: f64) -> f64 {
    let (mut at, mut left) = (from, seconds);
    loop {
        let stretch = stretch_at(changes, base, at);
        let pace = Pace::new(stretch.bpm, stretch.slope, 1.0);
        match stretch.until.map(|until| (until, pace.time(until - at))) {
            Some((until, takes)) if takes <= left => (at, left) = (until, left - takes),
            _ => return at + pace.ticks(left),
        }
    }
}
