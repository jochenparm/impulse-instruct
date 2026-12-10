//! Listening to the mix off the audio thread: the callback writes a point
//! of the mix (a track or bus after its fader, or the master as heard) into
//! a ring of its last seconds; anyone may copy the newest of it.  Samples
//! are atomics, so a copy never races the callback; what the callback
//! overwrote during a copy is left out of it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use km_ipc::shm::MAX_FRAMES;

/// Seconds a ring holds.
pub const SECONDS: u32 = 10;

pub struct ListenRing {
    left: Box<[AtomicU32]>,
    right: Box<[AtomicU32]>,
    /// Frames written since the ring was made.
    written: AtomicU64,
}

/// Of the frames `from..w1` copied while the writer went from `w1` to
/// `w2`, those it cannot have overwritten (it may be a block past `w2`).
pub fn intact(from: u64, w1: u64, w2: u64, len: u64) -> std::ops::Range<u64> {
    let safe = (w2 + MAX_FRAMES as u64).saturating_sub(len);
    from.max(safe).min(w1)..w1
}

impl ListenRing {
    pub fn new(sample_rate: u32) -> ListenRing {
        let len = (sample_rate * SECONDS) as usize + 2 * MAX_FRAMES;
        let zeros = || (0..len).map(|_| AtomicU32::new(0)).collect();
        ListenRing {
            left: zeros(),
            right: zeros(),
            written: AtomicU64::new(0),
        }
    }

    /// Append a block (on the audio thread: no allocation, no lock).
    pub fn write(&self, left: &[f32], right: &[f32]) {
        let len = self.left.len() as u64;
        let w = self.written.load(Ordering::Relaxed);
        for (i, (l, r)) in left.iter().zip(right).enumerate() {
            let at = ((w + i as u64) % len) as usize;
            self.left[at].store(l.to_bits(), Ordering::Relaxed);
            self.right[at].store(r.to_bits(), Ordering::Relaxed);
        }
        let n = left.len().min(right.len()) as u64;
        self.written.store(w + n, Ordering::Release);
    }

    /// Frames written since the ring was made.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// The newest `frames` frames (fewer if the ring has not heard that
    /// many yet), the oldest first.
    pub fn read(&self, frames: usize) -> Vec<[f32; 2]> {
        let len = self.left.len() as u64;
        let most = len - 2 * MAX_FRAMES as u64;
        let w1 = self.written();
        let from = w1.saturating_sub((frames as u64).min(most));
        let (copy, keep) = self.copy(from, w1);
        copy[(keep.start - from) as usize..].to_vec()
    }

    /// Every frame written from frame `from` on, or `None` when some of
    /// them are overwritten already.
    pub fn read_since(&self, from: u64) -> Option<Vec<[f32; 2]>> {
        let w1 = self.written();
        let from = from.min(w1);
        let (copy, keep) = self.copy(from, w1);
        (keep.start == from).then_some(copy)
    }

    /// Frames `from..w1`, and which of them are intact.
    fn copy(&self, from: u64, w1: u64) -> (Vec<[f32; 2]>, std::ops::Range<u64>) {
        let len = self.left.len() as u64;
        let copy = (from..w1)
            .map(|i| {
                let at = (i % len) as usize;
                let (l, r) = (&self.left[at], &self.right[at]);
                let sample = |s: &AtomicU32| f32::from_bits(s.load(Ordering::Relaxed));
                [sample(l), sample(r)]
            })
            .collect();
        (copy, intact(from, w1, self.written(), len))
    }
}
