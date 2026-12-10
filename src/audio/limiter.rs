//! The master's safety limiter: a brick-wall peak limiter with lookahead.
//! Allocation-free in `process()`; its ring is allocated once in `new()`.

// ─── Brick-wall lookahead limiter ─────────────────────────────────────────────
//
// Peak limiter with a fixed-size lookahead ring.  Reads the future N samples,
// computes the running peak, and ramps the gain *down* before the peak hits
// the output — so the actual ceiling is never overshot.  Release ramps the
// gain back up between peaks.  As a final safety net, the output is hard-
// clipped at the user ceiling, which is inaudible in normal operation but
// catches numerical edge cases.
//
// `threshold`: 0–1 → −24..0 dB (where limiting kicks in).
// `ceiling`:   0–1 → −12..0 dB (absolute output ceiling).
// `release`:   0–1 → 5–500 ms recovery time.
// `lookahead`: 0–1 → 0.5–10 ms peek window.

const LIMITER_BUF: usize = 1024; // ~21 ms @ 48 kHz — heap-allocated at construction

pub struct Limiter {
    /// Pre-allocated lookahead buffer; size never changes after `new()`.
    buf: Box<[f32; LIMITER_BUF]>,
    write: usize,
    /// Smoothed gain reduction in linear units (1.0 = no reduction).
    gain: f32,
    /// Running max of |x| across the lookahead window — recomputed lazily so
    /// we don't scan every sample (the running window is cheap to maintain
    /// since the buffer is small).
    win_peak: f32,
}

impl Limiter {
    pub fn new() -> Self {
        Self {
            buf: Box::new([0.0; LIMITER_BUF]),
            write: 0,
            gain: 1.0,
            win_peak: 0.0,
        }
    }

    pub fn process(
        &mut self,
        input: f32,
        threshold: f32,
        ceiling: f32,
        release: f32,
        lookahead: f32,
        sr: f32,
    ) -> f32 {
        let look_s = ((0.0005 + lookahead.clamp(0.0, 1.0) * 0.0095) * sr) as usize;
        let look_s = look_s.clamp(2, LIMITER_BUF - 2);
        // Threshold 0..1 → −24..0 dB.  Ceiling 0..1 → −12..0 dB.
        let thr_lin = 10.0f32.powf((-24.0 * (1.0 - threshold)) / 20.0);
        let ceil_lin = 10.0f32.powf((-12.0 * (1.0 - ceiling)) / 20.0);
        let rel_s = (0.005 + release.clamp(0.0, 1.0) * 0.495) * sr;
        let rel_coef = (-1.0 / rel_s).exp();

        // Write current sample into ring at write head.
        self.buf[self.write] = input;
        // Read the (write - lookahead) sample as the delayed output.
        let read = (self.write + LIMITER_BUF - look_s) & (LIMITER_BUF - 1);
        let delayed = self.buf[read];

        // Update running peak across the next `look_s` samples.  Cheap full
        // scan since the window is small (≤480 samples) and we avoid the
        // book-keeping of a true monotonic deque.
        let mut peak = 0.0f32;
        for i in 0..look_s {
            let idx = (read + i) & (LIMITER_BUF - 1);
            let m = self.buf[idx].abs();
            if m > peak {
                peak = m;
            }
        }
        self.win_peak = peak;

        // Target gain so peak·gain ≤ ceiling.  Limit only when over threshold.
        let target = if peak > thr_lin {
            (ceil_lin / peak).min(1.0)
        } else {
            1.0
        };
        // Attack is instantaneous (lookahead lets us pre-empt); release is
        // exponential.  Going *down* (gain reduction) snaps to target,
        // going *up* eases via `rel_coef`.
        if target < self.gain {
            self.gain = target;
        } else {
            self.gain = target + (self.gain - target) * rel_coef;
        }

        self.write = (self.write + 1) & (LIMITER_BUF - 1);
        let y = delayed * self.gain;
        // Final hard clip at the ceiling — safety net for the rare case the
        // attack hasn't quite caught up (e.g. peak ramped between scans).
        y.clamp(-ceil_lin, ceil_lin)
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new()
    }
}

/// The master's safety limiter settings, as for [`Limiter::process`]:
/// limit only above 0 dBFS, never past -0.36 dBFS, 0.5 ms lookahead.
pub const SAFETY: (f32, f32, f32, f32) = (1.0, 0.97, 0.2, 0.0);

/// [`Limiter`] for a stereo pair: one gain for both channels, from the
/// louder of the two, so limiting never shifts the stereo image.  Its
/// settings are fixed at construction, so `process` does no `powf`.
pub struct StereoLimiter {
    buf: Box<[[f32; 2]; LIMITER_BUF]>,
    write: usize,
    gain: f32,
    look: usize,
    threshold: f32,
    ceiling: f32,
    release: f32,
}

impl StereoLimiter {
    /// A limiter at sample rate `sr`; the settings mean what they mean for
    /// [`Limiter::process`].
    pub fn new((threshold, ceiling, release, lookahead): (f32, f32, f32, f32), sr: f32) -> Self {
        let look = ((0.0005 + lookahead.clamp(0.0, 1.0) * 0.0095) * sr) as usize;
        let release_samples = (0.005 + release.clamp(0.0, 1.0) * 0.495) * sr;
        Self {
            buf: Box::new([[0.0; 2]; LIMITER_BUF]),
            write: 0,
            gain: 1.0,
            look: look.clamp(2, LIMITER_BUF - 2),
            threshold: 10.0f32.powf((-24.0 * (1.0 - threshold)) / 20.0),
            ceiling: 10.0f32.powf((-12.0 * (1.0 - ceiling)) / 20.0),
            release: (-1.0 / release_samples).exp(),
        }
    }

    /// Frames between a frame going in and coming out.
    pub fn delay(&self) -> usize {
        self.look
    }

    /// One frame in, the frame from [`delay`](Self::delay) frames ago out.
    /// The gain it applies now: 1 when it is not limiting.
    pub fn gain(&self) -> f32 {
        self.gain
    }

    pub fn process(&mut self, (left, right): (f32, f32)) -> (f32, f32) {
        const MASK: usize = LIMITER_BUF - 1;
        self.buf[self.write] = [left, right];
        let read = (self.write + LIMITER_BUF - self.look) & MASK;
        let [out_l, out_r] = self.buf[read];
        // The loudest frame from the one going out to the newest.
        let mut peak = 0.0f32;
        for i in 0..=self.look {
            let [l, r] = self.buf[(read + i) & MASK];
            peak = peak.max(l.abs()).max(r.abs());
        }
        let target = if peak > self.threshold {
            (self.ceiling / peak).min(1.0)
        } else {
            1.0
        };
        self.gain = if target < self.gain {
            target
        } else {
            target + (self.gain - target) * self.release
        };
        self.write = (self.write + 1) & MASK;
        let limit = |x: f32| (x * self.gain).clamp(-self.ceiling, self.ceiling);
        (limit(out_l), limit(out_r))
    }
}
