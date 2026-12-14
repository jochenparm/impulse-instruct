//! Timestamp input independently of monitoring. Only the device thread writes.
//! The recording worker crops against the audible transport, before mixer effects.
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::VecDeque;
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
    history: Mutex<History>,
    pub rate: u32,
}

// A callback may cover the end of one take and the beginning of the next.
// Readers have independent positions even while a previous take is landing.
struct History {
    rx: Consumer<Packet>,
    packets: VecDeque<Packet>,
}

impl History {
    fn collect(&mut self, rate: u32) {
        while let Ok(packet) = self.rx.pop() {
            let oldest = packet.index.saturating_sub(u64::from(rate) / 2);
            while self
                .packets
                .front()
                .is_some_and(|p| p.index + p.count as u64 <= oldest)
            {
                self.packets.pop_front();
            }
            self.packets.push_back(packet);
        }
    }
}

pub(super) fn channel(rate: u32) -> (Writer, Arc<Tape>) {
    // A quarter second at the smallest device period of 16 frames.
    let (tx, rx) = RingBuffer::new(rate as usize / 64);
    (
        Writer { tx, next: 0, rate },
        Arc::new(Tape {
            history: Mutex::new(History {
                rx,
                packets: VecDeque::new(),
            }),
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
        self.history.lock().unwrap().collect(self.rate);
    }

    pub(crate) fn from(self: &Arc<Self>, start: Instant) -> Recording {
        Recording {
            tape: self.clone(),
            start,
            next: None,
            overrun: false,
            samples: Vec::new(),
        }
    }
}

pub(crate) struct Recording {
    tape: Arc<Tape>,
    start: Instant,
    next: Option<u64>,
    overrun: bool,
    pub samples: Vec<[f32; 2]>,
}

impl Recording {
    pub fn rate(&self) -> u32 {
        self.tape.rate
    }

    pub fn drain(&mut self) {
        if self.overrun {
            return;
        }
        let mut history = self.tape.history.lock().unwrap();
        history.collect(self.rate());
        let next = self.next.unwrap_or_default();
        let start = history.packets.partition_point(|p| p.index < next);
        let mut previous_end = 0;
        for packet in history.packets.range(start..) {
            let offset = if let Some(expected) = self.next {
                if expected != packet.index {
                    self.overrun = true;
                    return;
                }
                0
            } else {
                let elapsed = self.start.saturating_duration_since(packet.first);
                let before = (elapsed.as_secs_f64() * f64::from(self.rate())).round() as usize;
                if before >= packet.count {
                    previous_end = packet.index + packet.count as u64;
                    continue;
                }
                let late = packet.first.saturating_duration_since(self.start);
                let silence = (late.as_secs_f64() * f64::from(self.rate())).round() as usize;
                if silence > 0 && previous_end != packet.index {
                    self.overrun = true;
                    return;
                }
                self.samples.resize(silence, [0.; 2]);
                before
            };
            self.samples
                .extend_from_slice(&packet.samples[offset..packet.count]);
            self.next = Some(packet.index + packet.count as u64);
        }
    }

    /// The last input period may reach the application after the stop command.
    pub fn finish(mut self, count: usize) -> Result<Vec<[f32; 2]>, String> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.samples.len() < count {
            self.drain();
            if self.samples.len() >= count {
                break;
            }
            // A gap after Stop cannot invalidate an already complete take.
            if self.overrun {
                return Err("Audio input overrun during recording".into());
            }
            if self.tape.history.lock().unwrap().rx.is_abandoned() || Instant::now() >= deadline {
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
    fn short_stop_start_keeps_both_halves_of_a_late_input_period() {
        for next_first in [false, true] {
            let (mut tx, tape) = channel(48000);
            let at = Instant::now() - Duration::from_millis(6);
            let mut first = tape.from(at);
            tx.write(at, (0..48).map(|i| [i as f32; 2]));
            first.drain();
            let second = tape.from(at + Duration::from_millis(2));
            tx.write(
                at + Duration::from_millis(1),
                (48..144).map(|i| [i as f32; 2]),
            );
            drop(tx);
            let (a, b) = if next_first {
                let b = second.finish(48).unwrap();
                (first.finish(96).unwrap(), b)
            } else {
                (first.finish(96).unwrap(), second.finish(48).unwrap())
            };
            assert_eq!(a[95], [95.; 2]);
            assert_eq!(b[0], [96.; 2]);
            assert_eq!(b[47], [143.; 2]);
        }
    }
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
    fn only_a_gap_in_the_recorded_range_is_an_overrun() {
        let (mut writer, tape) = channel(48000);
        let at = Instant::now();
        writer.write(at, (0..96).map(|i| [i as f32; 2]));
        writer.next += 96;
        writer.write(at + Duration::from_millis(4), std::iter::once([0.75; 2]));
        drop(writer);
        let starts_in_gap = tape.from(at + Duration::from_millis(3));
        assert!(starts_in_gap.finish(49).unwrap_err().contains("overrun"));
        assert_eq!(tape.from(at).finish(96).unwrap()[95], [95.; 2]);
        assert_eq!(
            tape.from(at + Duration::from_millis(4)).finish(1).unwrap(),
            [[0.75; 2]]
        );
    }

    #[test]
    fn a_late_device_may_pad_the_start_but_never_splice_a_gap() {
        let (mut writer, tape) = channel(48000);
        let at = Instant::now();
        writer.write(at + Duration::from_millis(1), std::iter::once([0.5; 2]));
        drop(writer);
        let take = tape.from(at).finish(49).unwrap();
        assert_eq!(take[..48], [[0.; 2]; 48]);
        assert_eq!(take[48], [0.5; 2]);
    }

    #[test]
    fn recording_reports_dropped_frames_instead_of_splicing_across_a_gap() {
        let (mut tx, tape) = channel(48000);
        let now = Instant::now();
        tx.write(now, std::iter::once([1.; 2]));
        let mut take = tape.from(now);
        take.drain();
        tx.next += 17;
        tx.write(now, std::iter::once([0.; 2]));
        take.drain();
        assert!(take.finish(2).unwrap_err().contains("overrun"));
    }
}
