//! Kapellmeister's ALSA sequencer client: an output port for the tracks'
//! notes, scheduled on a queue on the high-resolution timer at the real
//! time each should leave; an input port that takes the MIDI of the ports
//! routes start at, and hears ports come and go; and the virtual ports
//! routes name, which other programs connect to.
//!
//! The kernel delivers scheduled notes independently of this program's
//! threads, at most one queue tick late.  Routed MIDI leaves at once.  The
//! `alsa` crate can neither set a queue's timer nor send scheduled events
//! from a client it does not own, so this module talks to alsa-lib
//! directly.

use std::ffi::{CString, c_int};
use std::ptr;
use std::time::Duration;

use alsa_sys as sys;

use crate::model::routing::Msg;

/// Ticks per second of the queue: events leave at most 250 µs late.
pub const TICK_RATE: u32 = 4000;

/// `SND_TIMER_GLOBAL_HRTIMER` in alsa-lib's timer.h (not in the bindings).
const GLOBAL_HRTIMER: c_int = 3;
// seq.h: port capabilities and types.
const CAP_READ: u32 = 1 << 0;
const CAP_WRITE: u32 = 1 << 1;
const CAP_SUBS_READ: u32 = 1 << 5;
const CAP_SUBS_WRITE: u32 = 1 << 6;
const TYPE_MIDI_GENERIC: u32 = 1 << 1;
const TYPE_APPLICATION: u32 = 1 << 20;
/// `SND_SEQ_CLIENT_SYSTEM` and `SND_SEQ_PORT_SYSTEM_ANNOUNCE`: where the
/// kernel announces clients and ports coming and going.
const ANNOUNCE: Addr = Addr { client: 0, port: 1 };

/// A sequencer address: client and port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

impl From<Message> for Msg {
    fn from(message: Message) -> Msg {
        match message {
            Message::NoteOn {
                channel,
                pitch,
                vel,
            } => Msg::NoteOn {
                channel,
                key: pitch,
                velocity: vel,
            },
            Message::NoteOff { channel, pitch } => Msg::NoteOff {
                channel,
                key: pitch,
                velocity: 0,
            },
        }
    }
}

fn check(what: &str, result: c_int) -> Result<c_int, String> {
    if result < 0 {
        Err(format!("ALSA sequencer, {what}: error {result}"))
    } else {
        Ok(result)
    }
}

pub struct Client {
    seq: *mut sys::snd_seq_t,
    port: i32,
    input: i32,
    queue: i32,
    client: i32,
}

/// What arrived at the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// A port appeared or changed.
    Changed,
    /// A client changed its advertised name or properties.
    ClientChanged(i32),
    /// The kernel dropped a port, or all ports of a client.
    Removed { client: i32, port: Option<i32> },
    /// A variable-length packet for the monitor (never forwarded by a route):
    /// its first bytes, as many as the monitor shows, and its whole length.
    SysEx {
        from: Addr,
        bytes: Vec<u8>,
        len: usize,
        time: Option<Duration>,
    },
    /// MIDI from `from`, arrived at our port `at`, at queue time `time`
    /// when the kernel stamped it.
    Midi {
        at: i32,
        from: Addr,
        msg: Msg,
        time: Option<Duration>,
    },
}

// SAFETY: the handle is used from one thread at a time (the owner's).
unsafe impl Send for Client {}

impl Client {
    /// Open a client called `name` with an output and an input port, start
    /// its queue on the high-resolution timer at [`TICK_RATE`], and listen
    /// for ports coming and going.
    pub fn open(name: &str) -> Result<Client, String> {
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let mut seq = ptr::null_mut();
        // SAFETY: plain alsa-lib calls with valid pointers; every object
        // allocated here is freed here, and the client is closed in `Drop`.
        unsafe {
            let duplex = sys::SND_SEQ_OPEN_DUPLEX;
            check(
                "open",
                sys::snd_seq_open(&mut seq, c"default".as_ptr(), duplex, 0),
            )?;
            let mut out = Client {
                seq,
                port: -1,
                input: -1,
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
            out.input = out.stamped_port(c"in", CAP_WRITE | CAP_SUBS_WRITE)?;
            out.connect_from(ANNOUNCE)?;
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
    /// [`drain`]: Client::drain
    pub fn send(&self, dest: Addr, at: Duration, message: Message) -> Result<(), String> {
        self.send_at(dest, at, message.into())
    }

    pub fn send_at(&self, dest: Addr, at: Duration, msg: Msg) -> Result<(), String> {
        // SAFETY: encode fills a fixed-length event and ALSA copies it into
        // the queue before the local value goes away.
        unsafe {
            let mut ev: sys::snd_seq_event_t = std::mem::zeroed();
            encode(msg, &mut ev);
            ev.flags = sys::SND_SEQ_TIME_STAMP_REAL | sys::SND_SEQ_TIME_MODE_ABS;
            ev.queue = self.queue as u8;
            ev.time.time = sys::snd_seq_real_time {
                tv_sec: at.as_secs() as u32,
                tv_nsec: at.subsec_nanos(),
            };
            ev.source.port = self.port as u8;
            ev.dest.client = dest.client as u8;
            ev.dest.port = dest.port as u8;
            check("output", sys::snd_seq_event_output(self.seq, &mut ev)).map(|_| ())
        }
    }

    /// Cancel this client's buffered and scheduled events for a port that left.
    /// A newly created port can have the same address before those events are due.
    pub(super) fn cancel_output(&self, dest: Addr) -> Result<(), String> {
        use alsa::seq::Remove;
        // SAFETY: ALSA initializes the filter, copies the destination, and
        // finishes using the filter before we free it.
        unsafe {
            let mut filter = ptr::null_mut();
            check(
                "allocate output filter",
                sys::snd_seq_remove_events_malloc(&mut filter),
            )?;
            let addr = sys::snd_seq_addr_t {
                client: dest.client as u8,
                port: dest.port as u8,
            };
            sys::snd_seq_remove_events_set_condition(
                filter,
                (Remove::OUTPUT | Remove::DEST).bits(),
            );
            sys::snd_seq_remove_events_set_queue(filter, self.queue);
            sys::snd_seq_remove_events_set_dest(filter, &addr);
            let result = sys::snd_seq_remove_events(self.seq, filter);
            sys::snd_seq_remove_events_free(filter);
            check("cancel output to departed port", result).map(|_| ())
        }
    }

    /// The port routed MIDI from other programs' ports arrives at.
    pub fn input_port(&self) -> i32 {
        self.input
    }

    /// This client's number.
    pub fn client(&self) -> i32 {
        self.client
    }

    /// A port of this client's own called `name`, which other programs can
    /// send to and take from.
    pub fn create_port(&self, name: &str) -> Result<i32, String> {
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let caps = CAP_READ | CAP_SUBS_READ | CAP_WRITE | CAP_SUBS_WRITE;
        self.stamped_port(&name, caps)
    }

    /// A port whose arrivals the kernel stamps with our queue's real time.
    fn stamped_port(&self, name: &std::ffi::CStr, caps: u32) -> Result<i32, String> {
        // SAFETY: a port info allocated, filled, used and freed here.
        unsafe {
            let mut info = ptr::null_mut();
            check("port info", sys::snd_seq_port_info_malloc(&mut info))?;
            sys::snd_seq_port_info_set_name(info, name.as_ptr());
            sys::snd_seq_port_info_set_capability(info, caps);
            sys::snd_seq_port_info_set_type(info, TYPE_MIDI_GENERIC | TYPE_APPLICATION);
            sys::snd_seq_port_info_set_timestamping(info, 1);
            sys::snd_seq_port_info_set_timestamp_real(info, 1);
            sys::snd_seq_port_info_set_timestamp_queue(info, self.queue);
            let made = sys::snd_seq_create_port(self.seq, info);
            let port = sys::snd_seq_port_info_get_port(info);
            sys::snd_seq_port_info_free(info);
            check("port", made).map(|_| port)
        }
    }

    pub fn delete_port(&self, port: i32) -> Result<(), String> {
        // SAFETY: this client's handle.
        check("delete port", unsafe {
            sys::snd_seq_delete_simple_port(self.seq, port)
        })
        .map(|_| ())
    }

    /// Take the MIDI `source` sends, on the input port.
    pub fn connect_from(&self, source: Addr) -> Result<(), String> {
        // SAFETY: this client's handle.
        let done =
            unsafe { sys::snd_seq_connect_from(self.seq, self.input, source.client, source.port) };
        check("subscribe", done).map(|_| ())
    }

    pub fn disconnect_from(&self, source: Addr) -> Result<(), String> {
        // SAFETY: this client's handle.
        let done = unsafe {
            sys::snd_seq_disconnect_from(self.seq, self.input, source.client, source.port)
        };
        check("unsubscribe", done).map(|_| ())
    }

    /// Send `msg` at once from our port `from`: to `to`, or to whoever is
    /// connected to `from` when `to` is `None`.
    pub fn send_now(&self, from: i32, to: Option<Addr>, msg: Msg) -> Result<(), String> {
        // SAFETY: an all-zero event is valid; filled in as a direct event,
        // alsa-lib hands it to the kernel at once.
        unsafe {
            let mut ev: sys::snd_seq_event_t = std::mem::zeroed();
            encode(msg, &mut ev);
            ev.queue = sys::SND_SEQ_QUEUE_DIRECT;
            ev.source.port = from as u8;
            match to {
                Some(dest) => {
                    ev.dest.client = dest.client as u8;
                    ev.dest.port = dest.port as u8;
                }
                None => {
                    ev.dest.client = sys::SND_SEQ_ADDRESS_SUBSCRIBERS;
                    ev.dest.port = sys::SND_SEQ_ADDRESS_UNKNOWN;
                }
            }
            check("send", sys::snd_seq_event_output_direct(self.seq, &mut ev)).map(|_| ())
        }
    }

    /// Deliver one complete, reviewed device template directly from our output port.
    pub(crate) fn send_sysex(&self, dest: Addr, bytes: &[u8]) -> Result<(), String> {
        let len = u32::try_from(bytes.len()).map_err(|_| "SysEx message too large")?;
        // SAFETY: ALSA copies the payload before the direct output call returns.
        unsafe {
            let mut ev: sys::snd_seq_event_t = std::mem::zeroed();
            ev.type_ = sys::SND_SEQ_EVENT_SYSEX as u8;
            ev.flags = sys::SND_SEQ_EVENT_LENGTH_VARIABLE;
            ev.queue = sys::SND_SEQ_QUEUE_DIRECT;
            ev.source.port = self.port as u8;
            ev.dest.client = dest.client as u8;
            ev.dest.port = dest.port as u8;
            ev.data.ext = sys::snd_seq_ev_ext_t {
                len,
                ptr: bytes.as_ptr().cast_mut().cast(),
            };
            check(
                "send SysEx",
                sys::snd_seq_event_output_direct(self.seq, &mut ev),
            )
            .map(|_| ())
        }
    }

    /// Wait up to `timeout` for something to arrive; whether it did.
    pub fn wait(&self, timeout: Duration) -> bool {
        // SAFETY: this client's handle, and space for as many descriptors
        // as it says it has.
        unsafe {
            if sys::snd_seq_event_input_pending(self.seq, 0) > 0 {
                return true;
            }
            let pollin = alsa::poll::Flags::IN.bits();
            let count = sys::snd_seq_poll_descriptors_count(self.seq, pollin);
            let empty = alsa::poll::pollfd {
                fd: -1,
                events: 0,
                revents: 0,
            };
            let mut fds = vec![empty; count.max(0) as usize];
            let space = fds.len() as u32;
            let filled = sys::snd_seq_poll_descriptors(self.seq, fds.as_mut_ptr(), space, pollin);
            fds.truncate(filled.max(0) as usize);
            let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            matches!(alsa::poll::poll(&mut fds, ms), Ok(n) if n > 0)
        }
    }

    /// The next thing that arrived, without waiting; `None` when nothing
    /// has (or nothing this client understands).
    pub fn read(&self) -> Option<Input> {
        // SAFETY: input is only read when some is pending, so this does not
        // block; the event stays valid until the next read, and is copied
        // out of before it.
        unsafe {
            while sys::snd_seq_event_input_pending(self.seq, 1) > 0 {
                let mut ev: *mut sys::snd_seq_event_t = ptr::null_mut();
                if sys::snd_seq_event_input(self.seq, &mut ev) < 0 || ev.is_null() {
                    // An overrun lost events; what follows is still good.
                    continue;
                }
                let ev = &*ev;
                let from = Addr {
                    client: i32::from(ev.source.client),
                    port: i32::from(ev.source.port),
                };
                let ty = u32::from(ev.type_);
                if from == ANNOUNCE
                    && (sys::SND_SEQ_EVENT_CLIENT_START..=sys::SND_SEQ_EVENT_PORT_CHANGE)
                        .contains(&ty)
                {
                    let about = ev.data.addr;
                    if i32::from(about.client) == self.client {
                        continue;
                    }
                    return Some(match ty {
                        // Discovery itself opens a portless ALSA client. Its first port
                        // will announce itself if it ever becomes a routing endpoint.
                        sys::SND_SEQ_EVENT_CLIENT_START => continue,
                        sys::SND_SEQ_EVENT_CLIENT_CHANGE => {
                            Input::ClientChanged(i32::from(about.client))
                        }
                        sys::SND_SEQ_EVENT_CLIENT_EXIT => Input::Removed {
                            client: i32::from(about.client),
                            port: None,
                        },
                        sys::SND_SEQ_EVENT_PORT_EXIT => Input::Removed {
                            client: i32::from(about.client),
                            port: Some(i32::from(about.port)),
                        },
                        _ => Input::Changed,
                    });
                }
                let stamp = ev.flags & sys::SND_SEQ_TIME_STAMP_MASK;
                let ours = i32::from(ev.queue) == self.queue;
                let time = (stamp == sys::SND_SEQ_TIME_STAMP_REAL && ours).then(|| {
                    let real = ev.time.time;
                    Duration::new(u64::from(real.tv_sec), real.tv_nsec)
                });
                if ty == sys::SND_SEQ_EVENT_SYSEX
                    && ev.flags & sys::SND_SEQ_EVENT_LENGTH_MASK
                        == sys::SND_SEQ_EVENT_LENGTH_VARIABLE
                {
                    // ALSA owns the variable-length event data until the next read.
                    let ext = ev.data.ext;
                    if !ext.ptr.is_null() && ext.len != 0 {
                        // A patch dump can be long: copy only what the monitor shows.
                        let len = ext.len as usize;
                        let shown = len.min(super::monitor::SYSEX_SHOWN);
                        let bytes =
                            std::slice::from_raw_parts(ext.ptr.cast::<u8>(), shown).to_vec();
                        return Some(Input::SysEx {
                            from,
                            bytes,
                            len,
                            time,
                        });
                    }
                }
                if let Some(msg) = decode(ev) {
                    let at = i32::from(ev.dest.port);
                    return Some(Input::Midi {
                        at,
                        from,
                        msg,
                        time,
                    });
                }
            }
            None
        }
    }

    /// Hand every queued event to the kernel.
    pub fn drain(&self) -> Result<(), String> {
        // SAFETY: this client's handle.
        check("drain", unsafe { sys::snd_seq_drain_output(self.seq) }).map(|_| ())
    }
}

impl Drop for Client {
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

/// What an event's data holds.
enum Data {
    Note(sys::snd_seq_ev_note),
    Control(sys::snd_seq_ev_ctrl),
    Nothing,
}

/// Fill in `ev`'s type and data for `msg`.
fn encode(msg: Msg, ev: &mut sys::snd_seq_event_t) {
    let note = |channel: u8, key: u8, velocity: u8| {
        Data::Note(sys::snd_seq_ev_note {
            channel: channel & 0x0F,
            note: key & 0x7F,
            velocity: velocity & 0x7F,
            off_velocity: 0,
            duration: 0,
        })
    };
    let control = |channel: u8, param: u8, value: i32| {
        Data::Control(sys::snd_seq_ev_ctrl {
            channel: channel & 0x0F,
            unused: [0; 3],
            param: u32::from(param),
            value,
        })
    };
    let (ty, data) = match msg {
        Msg::NoteOn {
            channel,
            key,
            velocity,
        } => (sys::SND_SEQ_EVENT_NOTEON, note(channel, key, velocity)),
        Msg::NoteOff {
            channel,
            key,
            velocity,
        } => (sys::SND_SEQ_EVENT_NOTEOFF, note(channel, key, velocity)),
        Msg::PolyPressure {
            channel,
            key,
            value,
        } => (sys::SND_SEQ_EVENT_KEYPRESS, note(channel, key, value)),
        Msg::Control {
            channel,
            controller,
            value,
        } => (
            sys::SND_SEQ_EVENT_CONTROLLER,
            control(channel, controller, i32::from(value)),
        ),
        Msg::Program { channel, program } => (
            sys::SND_SEQ_EVENT_PGMCHANGE,
            control(channel, 0, i32::from(program)),
        ),
        Msg::ChannelPressure { channel, value } => (
            sys::SND_SEQ_EVENT_CHANPRESS,
            control(channel, 0, i32::from(value)),
        ),
        Msg::PitchBend { channel, value } => (
            sys::SND_SEQ_EVENT_PITCHBEND,
            control(channel, 0, i32::from(value)),
        ),
        Msg::SongPosition { sixteenths } => (
            sys::SND_SEQ_EVENT_SONGPOS,
            control(0, 0, i32::from(sixteenths)),
        ),
        Msg::Clock => (sys::SND_SEQ_EVENT_CLOCK, Data::Nothing),
        Msg::Start => (sys::SND_SEQ_EVENT_START, Data::Nothing),
        Msg::Continue => (sys::SND_SEQ_EVENT_CONTINUE, Data::Nothing),
        Msg::Stop => (sys::SND_SEQ_EVENT_STOP, Data::Nothing),
    };
    ev.type_ = ty as u8;
    match data {
        Data::Note(note) => ev.data.note = note,
        Data::Control(control) => ev.data.control = control,
        Data::Nothing => {}
    }
}

/// The MIDI message `ev` carries, if it is one.
///
/// # Safety
/// `ev` is a valid event as alsa-lib delivered it.
unsafe fn decode(ev: &sys::snd_seq_event_t) -> Option<Msg> {
    let ty = u32::from(ev.type_);
    // SAFETY: each arm reads the union member alsa-lib fills for its type.
    let (note, control) = unsafe { (ev.data.note, ev.data.control) };
    let (channel, key, velocity) = (note.channel & 0x0F, note.note & 0x7F, note.velocity & 0x7F);
    let cc_channel = control.channel & 0x0F;
    let seven = |value: i32| value.clamp(0, 127) as u8;
    Some(match ty {
        sys::SND_SEQ_EVENT_NOTEON if velocity == 0 => Msg::NoteOff {
            channel,
            key,
            velocity: 0,
        },
        sys::SND_SEQ_EVENT_NOTEON => Msg::NoteOn {
            channel,
            key,
            velocity,
        },
        sys::SND_SEQ_EVENT_NOTEOFF => Msg::NoteOff {
            channel,
            key,
            velocity,
        },
        sys::SND_SEQ_EVENT_KEYPRESS => Msg::PolyPressure {
            channel,
            key,
            value: velocity,
        },
        sys::SND_SEQ_EVENT_CONTROLLER if control.param <= 127 => Msg::Control {
            channel: cc_channel,
            controller: control.param as u8,
            value: seven(control.value),
        },
        sys::SND_SEQ_EVENT_PGMCHANGE => Msg::Program {
            channel: cc_channel,
            program: seven(control.value),
        },
        sys::SND_SEQ_EVENT_CHANPRESS => Msg::ChannelPressure {
            channel: cc_channel,
            value: seven(control.value),
        },
        sys::SND_SEQ_EVENT_PITCHBEND => Msg::PitchBend {
            channel: cc_channel,
            value: control.value.clamp(-8192, 8191) as i16,
        },
        sys::SND_SEQ_EVENT_SONGPOS => Msg::SongPosition {
            sixteenths: control.value.clamp(0, 0x3FFF) as u16,
        },
        sys::SND_SEQ_EVENT_CLOCK => Msg::Clock,
        sys::SND_SEQ_EVENT_START => Msg::Start,
        sys::SND_SEQ_EVENT_CONTINUE => Msg::Continue,
        sys::SND_SEQ_EVENT_STOP => Msg::Stop,
        _ => return None,
    })
}
