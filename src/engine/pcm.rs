//! Sound from outside the plugins (speech, say) into a track's strip.  A
//! producer pushes mono samples at their own rate; they are resampled to
//! the engine's rate on the producer's thread and queued in a lock-free
//! ring, which the callback reads into the track's inserts, or straight
//! to its fader, pan and sends.  What is not queued in time is silence.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Seconds a ring holds.
pub const SECONDS: u32 = 10;

/// Mono samples at the engine's rate, from one producer to the callback.
pub struct PcmRing {
    samples: Box<[AtomicU32]>,
    /// Samples written since the ring was made (the producer's).
    written: AtomicU64,
    /// Samples read since the ring was made (the callback's).
    read: AtomicU64,
    /// Queued samples before this one are dropped (the producer's).
    drop_before: AtomicU64,
    /// Whether its producer still lives.
    open: AtomicBool,
    /// Taken from its track because another project was opened.
    retired: AtomicBool,
}

impl PcmRing {
    pub fn new(sample_rate: u32) -> PcmRing {
        let len = (sample_rate * SECONDS) as usize;
        PcmRing {
            samples: (0..len).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            read: AtomicU64::new(0),
            drop_before: AtomicU64::new(0),
            open: AtomicBool::new(true),
            retired: AtomicBool::new(false),
        }
    }

    /// No track plays it any more (another project was opened): what its
    /// producer still pushes goes nowhere.
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    /// Samples queued and not played yet.
    pub fn queued(&self) -> usize {
        let read = self.read.load(Ordering::Acquire);
        let from = read.max(self.drop_before.load(Ordering::Acquire));
        self.written.load(Ordering::Acquire).saturating_sub(from) as usize
    }

    /// Whether its producer still lives.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// Room for more samples (the producer's).
    fn room(&self) -> usize {
        let used = self.written.load(Ordering::Relaxed) - self.read.load(Ordering::Acquire);
        self.samples.len() - used as usize
    }

    /// Queue `samples`, which fit (the producer's).
    fn write(&self, samples: &[f32]) {
        let len = self.samples.len() as u64;
        let w = self.written.load(Ordering::Relaxed);
        for (i, s) in samples.iter().enumerate() {
            let at = ((w + i as u64) % len) as usize;
            self.samples[at].store(s.to_bits(), Ordering::Relaxed);
        }
        self.written
            .store(w + samples.len() as u64, Ordering::Release);
    }

    /// Fill `out` with the next queued samples and silence after them (on
    /// the audio thread: no allocation, no lock); answers how many were
    /// queued.
    pub fn read_into(&self, out: &mut [f32]) -> usize {
        let len = self.samples.len() as u64;
        let w = self.written.load(Ordering::Acquire);
        let r = self.read.load(Ordering::Relaxed);
        let r = r.max(self.drop_before.load(Ordering::Acquire).min(w));
        let n = (w - r).min(out.len() as u64) as usize;
        for (i, o) in out[..n].iter_mut().enumerate() {
            let at = ((r + i as u64) % len) as usize;
            *o = f32::from_bits(self.samples[at].load(Ordering::Relaxed));
        }
        out[n..].fill(0.0);
        self.read.store(r + n as u64, Ordering::Release);
        n
    }
}

/// Catmull-Rom between `h[1]` and `h[2]`, `t` of the way.
fn catmull_rom(h: [f32; 4], t: f32) -> f32 {
    let [p0, p1, p2, p3] = h;
    let cubic = 3.0 * (p1 - p2) + p3 - p0;
    let square = 2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3;
    p1 + 0.5 * t * (p2 - p0 + t * (square + t * cubic))
}

/// Streaming cubic resampling; at equal rates every sample passes
/// unchanged, two samples late.
#[derive(Clone, Debug)]
pub struct Resampler {
    /// The last four input samples.
    h: [f32; 4],
    /// Where the next output falls between `h[1]` and `h[2]`.
    t: f64,
    /// Input samples per output sample.
    step: f64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Resampler {
        Resampler {
            h: [0.0; 4],
            t: 0.0,
            step: f64::from(from) / f64::from(to),
        }
    }

    /// Change the input rate, keeping what came before.
    pub fn set_rates(&mut self, from: u32, to: u32) {
        self.step = f64::from(from) / f64::from(to);
    }

    /// The most outputs one input sample makes.
    pub fn most(&self) -> usize {
        (1.0 / self.step).ceil() as usize + 1
    }

    /// Take one input sample; its outputs go to `out`.
    pub fn feed(&mut self, sample: f32, out: &mut Vec<f32>) {
        let sample = if sample.is_finite() { sample } else { 0.0 };
        self.h = [self.h[1], self.h[2], self.h[3], sample];
        while self.t < 1.0 {
            out.push(catmull_rom(self.h, self.t as f32));
            self.t += self.step;
        }
        self.t -= 1.0;
    }
}

/// The producer's end of a track's ring.  Dropping it closes the ring:
/// what is queued still plays, then the track's strip goes.
pub struct PcmInput {
    ring: Arc<PcmRing>,
    rate: u32,
    from: u32,
    resampler: Resampler,
    scratch: Vec<f32>,
}

/// A ring for an engine at `sample_rate`, and its producer's end.
pub fn channel(sample_rate: u32) -> (PcmInput, Arc<PcmRing>) {
    let ring = Arc::new(PcmRing::new(sample_rate));
    let input = PcmInput {
        ring: ring.clone(),
        rate: sample_rate,
        from: sample_rate,
        resampler: Resampler::new(sample_rate, sample_rate),
        scratch: Vec::new(),
    };
    (input, ring)
}

impl PcmInput {
    /// Queue mono `samples` recorded at `rate` Hz.  Answers how many it
    /// took: when the ring is full (it holds [`SECONDS`]), push the rest
    /// later.
    pub fn push(&mut self, samples: &[f32], rate: u32) -> usize {
        if rate == 0 {
            return 0;
        }
        if rate != self.from {
            self.resampler.set_rates(rate, self.rate);
            self.from = rate;
        }
        let most = self.resampler.most();
        let room = self.ring.room();
        let mut out = std::mem::take(&mut self.scratch);
        let mut taken = 0;
        for &sample in samples {
            if out.len() + most > room {
                break;
            }
            self.resampler.feed(sample, &mut out);
            taken += 1;
        }
        self.ring.write(&out);
        out.clear();
        self.scratch = out;
        taken
    }

    /// Samples queued at the engine's rate and not played yet.
    pub fn queued(&self) -> usize {
        self.ring.queued()
    }

    /// Whether its track no longer takes it, because another project was
    /// opened: a new input is needed, for the track of that project.
    pub fn retired(&self) -> bool {
        self.ring.retired.load(Ordering::Acquire)
    }

    /// The engine's sample rate.
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Drop what is queued and not played yet (someone talks over it).
    pub fn clear(&mut self) {
        let written = self.ring.written.load(Ordering::Relaxed);
        self.ring.drop_before.store(written, Ordering::Release);
    }
}

impl Drop for PcmInput {
    fn drop(&mut self) {
        self.ring.open.store(false, Ordering::Release);
    }
}
