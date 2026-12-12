//! CLAP can collect several editor turns in one params.flush.
use super::{
    EDIT_RING, Edit, Edits, OutputEventBuffer, OutputEvents, TryPushError, UnknownEvent, edit_of,
};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

/// The plugin may request a flush from different threads. Never wait for
/// another producer. Keep at most as many times as we can forward edits.
pub(super) struct Requests {
    pending: AtomicBool,
    next: AtomicUsize,
    times: Box<[AtomicU64]>,
}

impl Default for Requests {
    fn default() -> Self {
        Self {
            pending: AtomicBool::new(false),
            next: AtomicUsize::new(0),
            times: (0..EDIT_RING).map(|_| AtomicU64::new(0)).collect(),
        }
    }
}

impl Requests {
    pub(super) fn push(&self, now: u64) {
        let i = self.next.fetch_add(1, Relaxed) % self.times.len();
        self.times[i].fetch_max(now, Release);
        self.pending.store(true, Release);
    }

    pub(super) fn take(&self, batch: &mut Batch) -> bool {
        batch.times.clear();
        if !self.pending.load(Relaxed) || !self.pending.swap(false, Acquire) {
            return false;
        }
        for time in &self.times {
            if time.load(Relaxed) != 0 {
                batch.times.push(time.swap(0, Acquire));
            }
        }
        batch.times.sort_unstable();
        !batch.times.is_empty()
    }
}

/// Scratch belongs to the single thread doing the flush. The audio thread
/// reserves all its storage at activation.
pub(super) struct Batch {
    times: Vec<u64>,
    edits: Vec<(u32, Edit, usize)>,
    open: Vec<(u32, usize)>,
    groups: usize,
    limit: usize,
    overflow: bool,
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            times: Vec::with_capacity(EDIT_RING),
            edits: Vec::with_capacity(EDIT_RING),
            open: Vec::with_capacity(EDIT_RING),
            groups: 0,
            limit: 0,
            overflow: false,
        }
    }
}

impl Batch {
    pub(super) fn deliver<T>(
        &mut self,
        mut sink: Edits<'_>,
        call: impl FnOnce(&mut OutputEvents<'_>) -> T,
    ) -> T {
        if self.times.len() <= 1 {
            let time = self.times.first().copied().unwrap_or(0);
            match &mut sink {
                Edits::Main(_, t) | Edits::Audio(_, _, _, t) => *t = time,
            }
            return call(&mut OutputEvents::from_buffer(&mut sink));
        }
        self.edits.clear();
        self.open.clear();
        self.groups = 0;
        self.overflow = false;
        self.limit = match &sink {
            Edits::Audio(ring, ..) => ring.slots(),
            Edits::Main(..) => usize::MAX,
        };
        let result = call(&mut OutputEvents::from_buffer(self));
        if self.overflow {
            sink.incomplete();
        }
        // A request carries no ID or count. An empty request cannot be
        // distinguished from an earlier empty one. Prefer the newer edit.
        let skip = self.times.len().saturating_sub(self.groups);
        for &(id, edit, group) in &self.edits {
            let when = self.times[(skip + group).min(self.times.len() - 1)];
            // Only the consumer can change the free space, by increasing it.
            let _ = sink.push(id, edit, when);
        }
        result
    }
}

impl OutputEventBuffer for Batch {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        let Some((id, edit)) = edit_of(event) else {
            return Ok(());
        };
        if self.edits.len() == self.limit {
            self.overflow = true;
            return Err(TryPushError::new());
        }
        let active = self.open.iter().position(|&(p, _)| p == id);
        let group = match (edit, active) {
            (Edit::Value(_), Some(i)) => self.open[i].1,
            (Edit::End, Some(i)) => self.open.swap_remove(i).1,
            _ => {
                let next = self.groups;
                self.groups += 1;
                if edit == Edit::Begin {
                    if let Some(i) = active {
                        self.open[i].1 = next;
                    } else {
                        self.open.push((id, next));
                    }
                }
                next
            }
        };
        self.edits.push((id, edit, group));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ClapId, EditInbox, Notice, ParamValueEvent, Pckn};
    use super::*;
    use clack_host::events::event_types::{ParamGestureBeginEvent, ParamGestureEndEvent};

    fn turn(out: &mut OutputEvents<'_>, value: f64) -> Result<(), TryPushError> {
        let id = ClapId::new(1);
        out.try_push(ParamGestureBeginEvent::new(0, id))?;
        out.try_push(ParamValueEvent::new(0, id, Pckn::match_all(), value))?;
        out.try_push(ParamGestureEndEvent::new(0, id))
    }

    #[test]
    fn one_timestamp_per_turn_even_on_either_side_of_a_history_move() {
        let requests = Requests::default();
        let mut batch = Batch::default();
        for (times, count, expected) in [
            (&[12, 85][..], 2, &[12, 85][..]),
            (&[12, 85, 90], 3, &[12, 85, 90]),
            (&[12, 85], 1, &[85]),
            (&[85], 2, &[85, 85]),
        ] {
            for &time in times {
                requests.push(time);
            }
            assert!(requests.take(&mut batch));
            let mut notices = Vec::new();
            batch.deliver(Edits::Main(&mut notices, 0), |out| {
                for n in 0..count {
                    turn(out, n as f64).unwrap();
                }
            });
            let got: Vec<_> = notices
                .iter()
                .map(|n| match n {
                    Notice::ParamEdit { at_ns: Some(t), .. } => *t,
                    _ => panic!("expected a dated edit"),
                })
                .collect();
            assert_eq!(
                got,
                expected.iter().flat_map(|&t| [t; 3]).collect::<Vec<_>>()
            );
            assert!(!requests.take(&mut batch));
        }
    }

    #[test]
    fn a_coalesced_flush_still_refuses_an_overflow_and_keeps_its_prefix() {
        let (mut ring, reader) = rtrb::RingBuffer::new(4);
        let mut inbox = EditInbox {
            receiver: Some(reader),
            ..Default::default()
        };
        let requests = Requests::default();
        for t in 1..=EDIT_RING as u64 + 1 {
            requests.push(t);
        }
        let mut batch = Batch::default();
        assert!(requests.take(&mut batch));
        assert_eq!(batch.times.len(), EDIT_RING);
        batch.deliver(Edits::audio(&mut ring, &inbox.stream, 0), |out| {
            turn(out, 0.25).unwrap();
            assert!(turn(out, 0.75).is_err());
        });
        assert!(!inbox.complete());
        inbox.collect();
        assert_eq!(inbox.notices.len(), 4);
        assert!(
            matches!(inbox.notices[3],Notice::ParamEdit{edit:Edit::Begin,at_ns:Some(t),..} if t==EDIT_RING as u64+1)
        );
    }
}
