//! MIDI output through the ALSA sequencer: one client with one output port
//! and a queue on the high-resolution timer, on which every event is
//! scheduled at the real time it should leave.
//!
//! The kernel then delivers it independently of this program's threads, at
//! most one queue tick late.  The `alsa` crate can neither set a queue's
//! timer nor send scheduled events from a client it does not own, so this
//! module talks to alsa-lib directly.

use std::ffi::{CString, c_int};
use std::ptr;
use std::time::Duration;

use alsa_sys as sys;

/// Ticks per second of the queue: events leave at most 250 µs late.
pub const TICK_RATE: u32 = 4000;

/// `SND_TIMER_GLOBAL_HRTIMER` in alsa-lib's timer.h (not in the bindings).
const GLOBAL_HRTIMER: c_int = 3;
// seq.h: port capabilities and types.
const CAP_READ: u32 = 1 << 0;
const CAP_SUBS_READ: u32 = 1 << 5;
const TYPE_MIDI_GENERIC: u32 = 1 << 1;
const TYPE_APPLICATION: u32 = 1 << 20;

/// A sequencer address: client and port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Addr {
    pub client: i32,
    pub port: i32,
}

/// A MIDI message this output sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    NoteOn { channel: u8, pitch: u8, vel: u8 },
    NoteOff { channel: u8, pitch: u8 },
}

fn check(what: &str, result: c_int) -> Result<c_int, String> {
    if result < 0 {
        Err(format!("ALSA sequencer, {what}: error {result}"))
    } else {
        Ok(result)
    }
}

pub struct SeqOut {
    seq: *mut sys::snd_seq_t,
    port: i32,
    queue: i32,
    client: i32,
}

// SAFETY: the handle is used from one thread at a time (the owner's).
unsafe impl Send for SeqOut {}

impl SeqOut {
    /// Open a client called `name` with an output port, and start its queue
    /// on the high-resolution timer at [`TICK_RATE`].
    pub fn open(name: &str) -> Result<SeqOut, String> {
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let mut seq = ptr::null_mut();
        // SAFETY: plain alsa-lib calls with valid pointers; every object
        // allocated here is freed here, and the client is closed in `Drop`.
        unsafe {
            let output = sys::SND_SEQ_OPEN_OUTPUT;
            check(
                "open",
                sys::snd_seq_open(&mut seq, c"default".as_ptr(), output, 0),
            )?;
            let mut out = SeqOut {
                seq,
                port: -1,
                queue: -1,
                client: -1,
            };
            check("name", sys::snd_seq_set_client_name(seq, name.as_ptr()))?;
            out.client = check("client id", sys::snd_seq_client_id(seq))?;
            let (caps, kind) = (
                CAP_READ | CAP_SUBS_READ,
                TYPE_MIDI_GENERIC | TYPE_APPLICATION,
            );
            let port = sys::snd_seq_create_simple_port(seq, c"out".as_ptr(), caps, kind);
            out.port = check("port", port)?;
            out.queue = check("queue", sys::snd_seq_alloc_named_queue(seq, name.as_ptr()))?;
            out.set_timer(TICK_RATE)?;
            let start = sys::SND_SEQ_EVENT_START as c_int;
            let queue = out.queue;
            check(
                "start",
                sys::snd_seq_control_queue(seq, queue, start, 0, ptr::null_mut()),
            )?;
            check("drain", sys::snd_seq_drain_output(seq))?;
            Ok(out)
        }
    }

    /// Put the queue on the high-resolution timer at `hz` ticks per second.
    unsafe fn set_timer(&self, hz: u32) -> Result<(), String> {
        // SAFETY: as in `open`.
        unsafe {
            let mut timer = ptr::null_mut();
            check("timer", sys::snd_seq_queue_timer_malloc(&mut timer))?;
            let mut id = ptr::null_mut();
            if let Err(e) = check("timer id", sys::snd_timer_id_malloc(&mut id)) {
                sys::snd_seq_queue_timer_free(timer);
                return Err(e);
            }
            sys::snd_seq_get_queue_timer(self.seq, self.queue, timer);
            sys::snd_timer_id_set_class(id, sys::SND_TIMER_CLASS_GLOBAL);
            sys::snd_timer_id_set_sclass(id, sys::SND_TIMER_SCLASS_NONE as c_int);
            sys::snd_timer_id_set_card(id, -1);
            sys::snd_timer_id_set_device(id, GLOBAL_HRTIMER);
            sys::snd_timer_id_set_subdevice(id, 0);
            sys::snd_seq_queue_timer_set_type(timer, sys::SND_SEQ_TIMER_ALSA);
            sys::snd_seq_queue_timer_set_id(timer, id);
            // For a queue on an ALSA timer this is the tick rate it asks for.
            sys::snd_seq_queue_timer_set_resolution(timer, hz);
            let set = sys::snd_seq_set_queue_timer(self.seq, self.queue, timer);
            sys::snd_timer_id_free(id);
            sys::snd_seq_queue_timer_free(timer);
            check("set timer", set).map(|_| ())
        }
    }

    /// This client's output port.
    pub fn addr(&self) -> Addr {
        Addr {
            client: self.client,
            port: self.port,
        }
    }

    /// The queue's real time.
    pub fn now(&self) -> Result<Duration, String> {
        // SAFETY: a status object allocated, read and freed here.
        unsafe {
            let mut status = ptr::null_mut();
            check("status", sys::snd_seq_queue_status_malloc(&mut status))?;
            let got = sys::snd_seq_get_queue_status(self.seq, self.queue, status);
            let time = *sys::snd_seq_queue_status_get_real_time(status);
            sys::snd_seq_queue_status_free(status);
            check("queue status", got)?;
            Ok(Duration::new(u64::from(time.tv_sec), time.tv_nsec))
        }
    }

    /// Schedule `message` for `dest` at queue time `at`.  Call [`drain`]
    /// to hand what was queued to the kernel.
    ///
    /// [`drain`]: SeqOut::drain
    pub fn send(&self, dest: Addr, at: Duration, message: Message) -> Result<(), String> {
        let (kind, channel, pitch, vel) = match message {
            Message::NoteOn {
                channel,
                pitch,
                vel,
            } => (sys::SND_SEQ_EVENT_NOTEON, channel, pitch, vel),
            Message::NoteOff { channel, pitch } => (sys::SND_SEQ_EVENT_NOTEOFF, channel, pitch, 0),
        };
        // SAFETY: an all-zero event is valid; the fields set make it a note
        // event at an absolute real time on this client's queue, which
        // alsa-lib copies into its output buffer.
        unsafe {
            let mut ev: sys::snd_seq_event_t = std::mem::zeroed();
            ev.type_ = kind as u8;
            ev.flags = sys::SND_SEQ_TIME_STAMP_REAL | sys::SND_SEQ_TIME_MODE_ABS;
            ev.queue = self.queue as u8;
            ev.time.time = sys::snd_seq_real_time {
                tv_sec: at.as_secs() as u32,
                tv_nsec: at.subsec_nanos(),
            };
            ev.source.port = self.port as u8;
            ev.dest.client = dest.client as u8;
            ev.dest.port = dest.port as u8;
            ev.data.note = sys::snd_seq_ev_note {
                channel: channel & 0x0F,
                note: pitch & 0x7F,
                velocity: vel & 0x7F,
                off_velocity: 0,
                duration: 0,
            };
            check("output", sys::snd_seq_event_output(self.seq, &mut ev)).map(|_| ())
        }
    }

    /// Hand every queued event to the kernel.
    pub fn drain(&self) -> Result<(), String> {
        // SAFETY: this client's handle.
        check("drain", unsafe { sys::snd_seq_drain_output(self.seq) }).map(|_| ())
    }
}

impl Drop for SeqOut {
    fn drop(&mut self) {
        // SAFETY: the client opened in `open`, closed once.
        unsafe {
            if self.queue >= 0 {
                sys::snd_seq_free_queue(self.seq, self.queue);
            }
            sys::snd_seq_close(self.seq);
        }
    }
}
