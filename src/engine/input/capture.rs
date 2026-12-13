//! Timestamp input independently of monitoring. Only the device thread writes.
//! The recording worker crops against the audible transport, before mixer effects.
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BLOCK: usize = 128;

struct Packet {
    first: Instant,
    index: u64,
    count: usize,
    samples: [[f32; 2]; BLOCK],
}

pub(super) struct Writer {
    tx: Producer<Packet>,
    next: u64,
    rate: u32,
}

pub(crate) struct Tape {
    rx: Mutex<Consumer<Packet>>,
    keep: usize,
    pub rate: u32,
}

pub(super) fn channel(rate: u32) -> (Writer, Arc<Tape>) {
    // At the smallest device period one second takes one packet per 16 frames.
    let keep = rate as usize / 32;
    let (tx, rx) = RingBuffer::new(keep * 2);
    (
        Writer { tx, next: 0, rate },
        Arc::new(Tape {
            rx: Mutex::new(rx),
            keep,
            rate,
        }),
    )
}

impl Writer {
    pub(super) fn write(&mut self, at: Instant, samples: impl Iterator<Item = [f32; 2]>) {
        let start = self.next;
        let mut frames = samples.peekable();
        while frames.peek().is_some() {
            let first =
                at + Duration::from_secs_f64((self.next - start) as f64 / f64::from(self.rate));
            let mut packet = Packet {
                first,
                index: self.next,
                count: 0,
                samples: [[0.; 2]; BLOCK],
            };
            for pair in frames.by_ref().take(BLOCK) {
                packet.samples[packet.count] = pair;
                packet.count += 1;
            }
            // Advance on overrun too. The next packet tells the reader where the gap is.
            self.next += packet.count as u64;
            let _ = self.tx.push(packet);
        }
    }
}

impl Tape {
    pub(super) fn trim(&self) {
        let mut rx = self.rx.lock().unwrap();
        while rx.slots() > self.keep {
            let _ = rx.pop();
        }
    }

    pub(crate) fn from(self: &Arc<Self>, start: Instant) -> Recording {
        Recording {
            tape: self.clone(),
            start,
            next: None,
            samples: Vec::new(),
        }
    }
}

pub(crate) struct Recording {
    tape: Arc<Tape>,
    start: Instant,
    next: Option<u64>,
    pub samples: Vec<[f32; 2]>,
}

impl Recording {
    pub fn rate(&self) -> u32 {
        self.tape.rate
    }

    pub fn drain(&mut self) -> Result<(), String> {
        let mut rx = self.tape.rx.lock().unwrap();
        while let Ok(packet) = rx.pop() {
            let offset = if let Some(expected) = self.next {
                if expected != packet.index {
                    return Err("Audio input overrun during recording".into());
                }
                0
            } else {
                let elapsed = self.start.saturating_duration_since(packet.first);
                let before = (elapsed.as_secs_f64() * f64::from(self.rate())).round() as usize;
                if before >= packet.count {
                    continue;
                }
                let late = packet.first.saturating_duration_since(self.start);
                let silence = (late.as_secs_f64() * f64::from(self.rate())).round() as usize;
                self.samples.resize(silence, [0.; 2]);
                before
            };
            self.samples
                .extend_from_slice(&packet.samples[offset..packet.count]);
            self.next = Some(packet.index + packet.count as u64);
        }
        Ok(())
    }

    /// The last input period may reach the application after the stop command.
    pub fn finish(mut self, count: usize) -> Result<Vec<[f32; 2]>, String> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.samples.len() < count {
            self.drain()?;
            if self.samples.len() >= count {
                break;
            }
            if self.tape.rx.lock().unwrap().is_abandoned() || Instant::now() >= deadline {
                return Err("Audio input stopped before the end of the take".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.samples.truncate(count);
        Ok(self.samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crop_at_the_audible_frame_even_when_input_arrives_late() {
        let (mut tx, tape) = channel(48000);
        let now = Instant::now();
        let downbeat = now - Duration::from_millis(3);
        tx.write(
            now - Duration::from_millis(7),
            (0..384).map(|i| [i as f32, -(i as f32)]),
        );
        let take = tape.from(downbeat).finish(95).unwrap();
        assert_eq!(take[0], [192., -192.]);
        assert_eq!(take[94], [286., -286.]);
    }

    #[test]
    fn recording_reports_dropped_frames_instead_of_splicing_across_a_gap() {
        let (mut tx, tape) = channel(48000);
        let now = Instant::now();
        tx.write(now, std::iter::once([1.; 2]));
        let mut take = tape.from(now);
        take.drain().unwrap();
        tx.next += 17;
        tx.write(now, std::iter::once([0.; 2]));
        assert!(take.drain().unwrap_err().contains("overrun"));
    }
}
