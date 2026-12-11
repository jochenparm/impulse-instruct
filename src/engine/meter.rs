//! Levels for the window and the API: the callback writes each strip's
//! peaks and its own load into atomics; anyone reads them, at any rate.
//! A level holds a peak and lets it fall 20 dB a second, so a reader that
//! looks seldom still sees what happened since.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// How fast a level falls, in decibels a second.
pub const FALL_DB: f32 = 20.0;

/// The factor a level falls by in `seconds`.
pub fn fall(seconds: f64) -> f32 {
    10f64.powf(-f64::from(FALL_DB) / 20.0 * seconds) as f32
}

fn load(at: &AtomicU32) -> f32 {
    f32::from_bits(at.load(Relaxed))
}

fn store(at: &AtomicU32, value: f32) {
    at.store(value.to_bits(), Relaxed);
}

/// One strip's level meter.
#[derive(Debug, Default)]
pub struct Meter {
    /// Each side's peak, falling (linear; 1 is full scale).
    level: [AtomicU32; 2],
    /// Each side's highest sample since the last reset.
    held: [AtomicU32; 2],
}

impl Meter {
    /// Each side's peak, falling 20 dB a second (linear; 1 is full scale).
    pub fn level(&self) -> [f32; 2] {
        [load(&self.level[0]), load(&self.level[1])]
    }

    /// Each side's highest sample since the last reset: above 1 it clipped.
    pub fn held(&self) -> [f32; 2] {
        [load(&self.held[0]), load(&self.held[1])]
    }

    pub fn reset(&self) {
        store(&self.held[0], 0.0);
        store(&self.held[1], 0.0);
    }

    /// Show silence on a strip the callback no longer mixes; its highest
    /// sample stays until a reset.
    pub fn silence(&self) {
        store(&self.level[0], 0.0);
        store(&self.level[1], 0.0);
    }

    /// Take a block (on the audio thread: no allocation, no lock); `fall`
    /// is what a level falls by over it.
    pub fn write(&self, left: &[f32], right: &[f32], fall: f32) {
        for (side, samples) in [left, right].into_iter().enumerate() {
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            let peak = if peak.is_finite() { peak } else { 0.0 };
            store(&self.level[side], peak.max(load(&self.level[side]) * fall));
            if peak > load(&self.held[side]) {
                store(&self.held[side], peak);
            }
        }
    }
}

/// What the engine reports of itself, written by the callback.
#[derive(Debug, Default)]
pub struct EngineStats {
    /// Share of a block's period the callback took, averaged over about a
    /// second (1: all of it).
    load: AtomicU32,
    /// The highest share lately, falling like a level.
    peak: AtomicU32,
    blocks: AtomicU64,
    /// Blocks in which a plugin chain gave nothing: still busy, late, or
    /// out of time.
    late_blocks: AtomicU64,
    /// The safety limiter's gain lately: 1 when it is not limiting.
    limiter: AtomicU32,
    /// Whether the callback thread got real-time priority.
    realtime: AtomicBool,
    /// Errors the sound card's stream reported.
    device_errors: AtomicU64,
}

/// A copy of [`EngineStats`] at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct EngineLine {
    pub load: f32,
    pub peak: f32,
    pub blocks: u64,
    pub late_blocks: u64,
    /// The safety limiter's gain lately, in decibels (0: not limiting).
    pub limiter_db: f32,
    pub realtime: bool,
    pub device_errors: u64,
}

impl EngineStats {
    pub fn line(&self) -> EngineLine {
        let limiter = load(&self.limiter);
        EngineLine {
            load: load(&self.load),
            peak: load(&self.peak),
            blocks: self.blocks.load(Relaxed),
            late_blocks: self.late_blocks.load(Relaxed),
            limiter_db: if limiter > 0.0 {
                20.0 * limiter.log10()
            } else {
                0.0
            },
            realtime: self.realtime.load(Relaxed),
            device_errors: self.device_errors.load(Relaxed),
        }
    }

    /// One callback: it took `share` of its period of `seconds`, some
    /// chain gave nothing if `late`, and the limiter's gain went down to
    /// `limiter` (on the audio thread).
    pub fn block(&self, share: f32, seconds: f64, late: bool, limiter: f32) {
        let share = if share.is_finite() {
            share.max(0.0)
        } else {
            0.0
        };
        // An average over about a second, whatever the period.
        let weight = (seconds as f32).clamp(0.0, 1.0);
        let blocks = self.blocks.fetch_add(1, Relaxed);
        let average = match blocks {
            0 => share,
            _ => load(&self.load) + (share - load(&self.load)) * weight,
        };
        store(&self.load, average);
        let falling = load(&self.peak) * fall(seconds);
        store(&self.peak, share.max(falling));
        if late {
            self.late_blocks.fetch_add(1, Relaxed);
        }
        store(&self.limiter, limiter);
    }

    pub fn set_realtime(&self, realtime: bool) {
        self.realtime.store(realtime, Relaxed);
    }

    pub fn device_error(&self) {
        self.device_errors.fetch_add(1, Relaxed);
    }
}
