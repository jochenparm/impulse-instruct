//! Measures how precisely the ALSA sequencer delivers MIDI on this machine: events scheduled on
//! a kernel queue ("scheduled") versus sleeping in user space and then sending ("sleep-send").
//!
//! Route: our output port -> "Midi Through" port 0 -> our input port. The input port stamps each
//! arriving event with the queue's real time ("queue" rows). The monotonic time at which this
//! process saw the event is recorded as well ("wall" rows).
//!
//! `--hrtimer <hz>` drives the queue from the high-resolution timer at that many ticks per second
//! instead of the default (the system timer at 1000 ticks per second).

use std::error::Error;
use std::thread::sleep;
use std::time::{Duration, Instant};

use alsa::Direction;
use alsa::poll::{Descriptors, poll};
use alsa::seq::{
    Addr, ClientIter, EvNote, Event, EventType, Input, PortCap, PortInfo, PortSubscribe,
    PortSubscribeIter, PortType, QuerySubsType, Seq,
};
use km_probe_io::percentile;

const EVENTS: usize = 2000;
const PERIOD: Duration = Duration::from_millis(10);
/// Scheduled events are handed to the kernel this many at a time ...
const BATCH: usize = 20;
/// ... this long before the first of them is due.
const LEAD: Duration = Duration::from_millis(200);

/// Per event index: its queue timestamp and the instant this process saw it.
type Arrivals = [Option<(Duration, Instant)>];

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hrtimer = match args.as_slice() {
        [] => None,
        [flag, hz] if flag == "--hrtimer" => Some(hz.parse::<u32>().map_err(|_| "bad --hrtimer")?),
        _ => return Err("usage: midi-jitter [--hrtimer <ticks per second>]".into()),
    };
    let seq = Seq::open(None, None, false)?;
    seq.set_client_name(c"km-probe midi-jitter")?;
    let me = seq.client_id()?;

    let through = ClientIter::new(&seq)
        .find(|c| c.get_name().is_ok_and(|n| n == "Midi Through"))
        .ok_or("no \"Midi Through\" sequencer client (is snd-seq-dummy loaded?)")?;
    let through = Addr {
        client: through.get_client(),
        port: 0,
    };
    // The test notes must not reach anything else that listens there.
    if PortSubscribeIter::new(&seq, through, QuerySubsType::READ)
        .next()
        .is_some()
    {
        return Err("Midi Through port 0 already has listeners; not sending test notes".into());
    }

    let hr_queue = hrtimer.map(hr::Queue::start).transpose()?;
    let queue = match &hr_queue {
        Some(hr) => hr.id,
        None => {
            let queue = seq.alloc_named_queue(c"km-probe")?;
            seq.control_queue(queue, EventType::Start, 0, None)?;
            seq.drain_output()?;
            queue
        }
    };

    let kind = PortType::MIDI_GENERIC | PortType::APPLICATION;
    let out_port = seq.create_simple_port(c"out", PortCap::READ | PortCap::SUBS_READ, kind)?;
    let mut inp = PortInfo::empty()?;
    inp.set_name(c"in");
    inp.set_capability(PortCap::WRITE | PortCap::SUBS_WRITE);
    inp.set_type(kind);
    inp.set_timestamping(true);
    inp.set_timestamp_real(true);
    inp.set_timestamp_queue(queue);
    seq.create_port(&inp)?;

    let out = Addr {
        client: me,
        port: out_port,
    };
    let inp = Addr {
        client: me,
        port: inp.get_port(),
    };
    let mut hops = vec![(out, through), (through, inp)];
    if let Some(hr) = &hr_queue {
        hops.push((hr.addr(), through));
    }
    for &(sender, dest) in &hops {
        let sub = PortSubscribe::empty()?;
        sub.set_sender(sender);
        sub.set_dest(dest);
        seq.subscribe_port(&sub)?;
    }

    let result = run(&seq, queue, out_port, hr_queue.as_ref());
    // Closing the client removes them as well; this covers the normal exit.
    for (sender, dest) in hops {
        seq.unsubscribe_port(sender, dest)?;
    }
    result
}

/// With `hr`, scheduled notes are sent by the client that owns the high-resolution queue: only
/// a client that uses a queue may schedule on it, and the `alsa` crate cannot declare that use.
fn run(seq: &Seq, queue: i32, port: i32, hr: Option<&hr::Queue>) -> Result<(), Box<dyn Error>> {
    // The queue's timer and its period bound how finely the kernel can place an event.
    let ours = format!("Timer for queue {queue} ");
    match std::fs::read_to_string("/proc/asound/seq/timer") {
        Ok(timers) => timers
            .lines()
            .skip_while(|line| !line.starts_with(&ours))
            .take(3)
            .for_each(|line| println!("{line}")),
        Err(e) => println!("queue timer unknown: /proc/asound/seq/timer: {e}"),
    }

    println!(
        "\n{EVENTS} note-ons {} ms apart; error = arrival - due time; all values in microseconds",
        PERIOD.as_millis()
    );
    let columns = "     mean       p50       p99     p99.9       max";
    println!(
        "{:<10} {:<5} {:>5} {:>4} | {:^49} | {:^49}",
        "method", "clock", "recv", "lost", "absolute error", "interval deviation from 10 ms"
    );
    println!("{:<27} | {columns} | {columns}", "");
    measure(seq, queue, port, hr, true)?;
    measure(seq, queue, port, None, false)
}

/// Sends all events with one method and prints its two table rows.
fn measure(
    seq: &Seq,
    queue: i32,
    port: i32,
    hr: Option<&hr::Queue>,
    scheduled: bool,
) -> Result<(), Box<dyn Error>> {
    let mut input = seq.input();
    let (q0, i0) = clock_pair(seq, queue)?;
    let t0 = q0 + Duration::from_millis(500);
    // Event k is due at queue time `due(k)`, which is the instant `at(due(k))`.
    let due = |k: usize| t0 + PERIOD * k as u32;
    let at = |q: Duration| i0 + (q - q0);
    let mut got = vec![None; EVENTS];
    let mut min_lead = Duration::MAX;

    for k in 0..EVENTS {
        let note = EvNote {
            channel: (k >> 7) as u8,
            note: (k & 127) as u8,
            velocity: 1,
            ..Default::default()
        };
        let mut ev = Event::new(EventType::Noteon, &note);
        ev.set_source(port);
        ev.set_subs();
        if scheduled {
            if k % BATCH == 0 {
                receive_until(seq, &mut input, at(due(k)) - LEAD, &mut got)?;
            }
            match hr {
                Some(hr) => hr.note(note.channel, note.note, due(k))?,
                None => {
                    ev.schedule_real(queue, false, due(k));
                    seq.event_output(&mut ev)?;
                }
            }
            if k % BATCH == BATCH - 1 {
                match hr {
                    Some(hr) => hr.drain()?,
                    None => _ = seq.drain_output()?,
                }
                let first = at(due(k + 1 - BATCH));
                min_lead = min_lead.min(first.saturating_duration_since(Instant::now()));
            }
        } else {
            sleep(at(due(k)).saturating_duration_since(Instant::now()));
            ev.set_direct();
            seq.event_output_direct(&mut ev)?;
            // Delivered inside the write: the event is already waiting on our input port.
            receive(&mut input, Instant::now(), &mut got)?;
        }
    }
    receive_until(seq, &mut input, at(due(EVENTS)) + LEAD, &mut got)?;

    let method = if scheduled { "scheduled" } else { "sleep-send" };
    let queue_err: Vec<Option<f64>> = (0..EVENTS)
        .map(|k| got[k].map(|(stamp, _)| micros(stamp) - micros(due(k))))
        .collect();
    let wall_err: Vec<Option<f64>> = (0..EVENTS)
        .map(|k| got[k].map(|(_, seen)| micros(seen - i0) - micros(due(k) - q0)))
        .collect();
    print_row(method, "queue", &queue_err);
    print_row(method, "wall", &wall_err);
    if scheduled {
        // The queue releases events on its timer ticks, so where T0 falls between two ticks
        // decides how late every event of this run is.
        println!(
            "{:<27} | first event due at queue time {:.3} ms; enqueued at least {} ms ahead",
            "",
            micros(t0) / 1e3,
            min_lead.as_millis()
        );
    }
    Ok(())
}

/// The queue's real time and the monotonic instant it was read at (tightest of 20 readings).
fn clock_pair(seq: &Seq, queue: i32) -> alsa::Result<(Duration, Instant)> {
    let mut best = (Duration::MAX, Duration::ZERO, Instant::now());
    for _ in 0..20 {
        let before = Instant::now();
        let q = seq.get_queue_status(queue)?.get_real_time();
        let took = before.elapsed();
        if took < best.0 {
            best = (took, q, before + took / 2);
        }
    }
    Ok((best.1, best.2))
}

/// Collects arriving events until `deadline`.
fn receive_until(
    seq: &Seq,
    input: &mut Input,
    deadline: Instant,
    got: &mut Arrivals,
) -> alsa::Result<()> {
    let mut fds = (seq, Some(Direction::Capture)).get()?;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        if poll(&mut fds, left.as_millis() as i32 + 1)? > 0 {
            receive(input, Instant::now(), got)?;
        }
    }
}

/// Reads everything waiting on the input port without blocking; `seen` is when we noticed it.
fn receive(input: &mut Input, seen: Instant, got: &mut Arrivals) -> alsa::Result<()> {
    while input.event_input_pending(true)? > 0 {
        let ev = input.event_input()?;
        if let (EventType::Noteon, Some(note), Some(stamp)) =
            (ev.get_type(), ev.get_data::<EvNote>(), ev.get_time())
            && let Some(slot) = got.get_mut((note.channel as usize) << 7 | note.note as usize)
        {
            *slot = Some((stamp, seen));
        }
    }
    Ok(())
}

fn micros(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

/// One table row from per-event errors (`None` = event never arrived).
fn print_row(method: &str, clock: &str, err: &[Option<f64>]) {
    let lost = err.iter().filter(|e| e.is_none()).count();
    let abs: Vec<f64> = err.iter().flatten().map(|e| e.abs()).collect();
    // Due times are exactly 10 ms apart, so the interval's deviation is the change in error.
    let dev: Vec<f64> = err
        .windows(2)
        .filter_map(|w| Some((w[1]? - w[0]?).abs()))
        .collect();
    println!(
        "{method:<10} {clock:<5} {:>5} {lost:>4} | {} | {}",
        abs.len(),
        stats(abs),
        stats(dev)
    );
}

/// mean, p50, p99, p99.9 and max.
fn stats(mut v: Vec<f64>) -> String {
    v.sort_by(f64::total_cmp);
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let max = v.last().copied().unwrap_or(f64::NAN);
    format!(
        "{mean:9.1} {:9.1} {:9.1} {:9.1} {max:9.1}",
        percentile(&v, 50.0),
        percentile(&v, 99.0),
        percentile(&v, 99.9)
    )
}

/// A queue on the high-resolution timer.  The `alsa` crate cannot set a queue's timer, and only
/// the client that owns a queue may, so a second client of this process owns it; events from the
/// main client are scheduled on it all the same.
mod hr {
    use std::ffi::c_int;
    use std::ptr;
    use std::time::Duration;

    use alsa_sys as sys;

    /// `SND_TIMER_GLOBAL_HRTIMER` in alsa-lib's timer.h (not in the generated bindings).
    const GLOBAL_HRTIMER: c_int = 3;

    // seq.h: port capabilities and types.
    const CAP_READ: u32 = 1 << 0;
    const CAP_SUBS_READ: u32 = 1 << 5;
    const TYPE_MIDI_GENERIC: u32 = 1 << 1;
    const TYPE_APPLICATION: u32 = 1 << 20;

    pub struct Queue {
        seq: *mut sys::snd_seq_t,
        pub id: i32,
        client: i32,
        port: i32,
    }

    fn check(what: &str, result: c_int) -> Result<c_int, String> {
        if result < 0 {
            Err(format!("{what}: ALSA error {result}"))
        } else {
            Ok(result)
        }
    }

    impl Queue {
        /// Allocate the queue, put it on the high-resolution timer at `hz` ticks per second and
        /// start it.
        pub fn start(hz: u32) -> Result<Queue, String> {
            let mut seq = ptr::null_mut();
            // SAFETY: plain alsa-lib calls with valid out-pointers; every object allocated here
            // is freed here, and the client and its queue are released in `Drop`.
            unsafe {
                let mode = sys::SND_SEQ_OPEN_OUTPUT;
                check(
                    "open",
                    sys::snd_seq_open(&mut seq, c"default".as_ptr(), mode, 0),
                )?;
                let mut queue = Queue {
                    seq,
                    id: -1,
                    client: check("client", sys::snd_seq_client_id(seq))?,
                    port: -1,
                };
                let (caps, kind) = (
                    CAP_READ | CAP_SUBS_READ,
                    TYPE_MIDI_GENERIC | TYPE_APPLICATION,
                );
                let port = sys::snd_seq_create_simple_port(seq, c"out".as_ptr(), caps, kind);
                queue.port = check("port", port)?;
                queue.id = check(
                    "queue",
                    sys::snd_seq_alloc_named_queue(seq, c"km-hr".as_ptr()),
                )?;
                let mut timer = ptr::null_mut();
                check("timer", sys::snd_seq_queue_timer_malloc(&mut timer))?;
                let mut id = ptr::null_mut();
                check("timer id", sys::snd_timer_id_malloc(&mut id))?;
                sys::snd_seq_get_queue_timer(seq, queue.id, timer);
                sys::snd_timer_id_set_class(id, sys::SND_TIMER_CLASS_GLOBAL);
                sys::snd_timer_id_set_sclass(id, sys::SND_TIMER_SCLASS_NONE as c_int);
                sys::snd_timer_id_set_card(id, -1);
                sys::snd_timer_id_set_device(id, GLOBAL_HRTIMER);
                sys::snd_timer_id_set_subdevice(id, 0);
                sys::snd_seq_queue_timer_set_type(timer, sys::SND_SEQ_TIMER_ALSA);
                sys::snd_seq_queue_timer_set_id(timer, id);
                // For a queue on an ALSA timer this is the tick rate it asks for, in Hz.
                sys::snd_seq_queue_timer_set_resolution(timer, hz);
                let set = sys::snd_seq_set_queue_timer(seq, queue.id, timer);
                sys::snd_timer_id_free(id);
                sys::snd_seq_queue_timer_free(timer);
                check("set timer", set)?;
                let start = sys::SND_SEQ_EVENT_START as c_int;
                let none = ptr::null_mut();
                check(
                    "start",
                    sys::snd_seq_control_queue(seq, queue.id, start, 0, none),
                )?;
                check("drain", sys::snd_seq_drain_output(seq))?;
                Ok(queue)
            }
        }
    }

    impl Queue {
        /// The output port the notes leave from.
        pub fn addr(&self) -> alsa::seq::Addr {
            alsa::seq::Addr {
                client: self.client,
                port: self.port,
            }
        }

        /// Schedule a note-on to the port's subscribers at queue time `due`.
        pub fn note(&self, channel: u8, note: u8, due: Duration) -> Result<(), String> {
            // SAFETY: an all-zero event is valid; the fields set make it a note-on scheduled
            // at an absolute real time on this client's queue, which alsa-lib copies.
            unsafe {
                let mut ev: sys::snd_seq_event_t = std::mem::zeroed();
                ev.type_ = sys::SND_SEQ_EVENT_NOTEON as u8;
                ev.flags = sys::SND_SEQ_TIME_STAMP_REAL | sys::SND_SEQ_TIME_MODE_ABS;
                ev.queue = self.id as u8;
                ev.time.time = sys::snd_seq_real_time {
                    tv_sec: due.as_secs() as u32,
                    tv_nsec: due.subsec_nanos(),
                };
                ev.source.port = self.port as u8;
                ev.dest.client = sys::SND_SEQ_ADDRESS_SUBSCRIBERS;
                ev.dest.port = sys::SND_SEQ_ADDRESS_UNKNOWN;
                ev.data.note = sys::snd_seq_ev_note {
                    channel,
                    note,
                    velocity: 1,
                    off_velocity: 0,
                    duration: 0,
                };
                check("output", sys::snd_seq_event_output(self.seq, &mut ev))?;
            }
            Ok(())
        }

        pub fn drain(&self) -> Result<(), String> {
            // SAFETY: this client's handle.
            check("drain", unsafe { sys::snd_seq_drain_output(self.seq) }).map(|_| ())
        }
    }

    impl Drop for Queue {
        fn drop(&mut self) {
            // SAFETY: the client opened in `start`, closed once.
            unsafe {
                if self.id >= 0 {
                    sys::snd_seq_free_queue(self.seq, self.id);
                }
                sys::snd_seq_close(self.seq);
            }
        }
    }
}
