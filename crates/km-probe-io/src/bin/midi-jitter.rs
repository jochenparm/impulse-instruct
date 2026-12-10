//! Measures how precisely the ALSA sequencer delivers MIDI on this machine: events scheduled on
//! a kernel queue ("scheduled") versus sleeping in user space and then sending ("sleep-send").
//!
//! Route: our output port -> "Midi Through" port 0 -> our input port. The input port stamps each
//! arriving event with the queue's real time ("queue" rows). The monotonic time at which this
//! process saw the event is recorded as well ("wall" rows).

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

    let queue = seq.alloc_named_queue(c"km-probe")?;
    seq.control_queue(queue, EventType::Start, 0, None)?;
    seq.drain_output()?;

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
    let hops = [(out, through), (through, inp)];
    for (sender, dest) in hops {
        let sub = PortSubscribe::empty()?;
        sub.set_sender(sender);
        sub.set_dest(dest);
        seq.subscribe_port(&sub)?;
    }

    let result = run(&seq, queue, out_port);
    // Closing the client removes them as well; this covers the normal exit.
    for (sender, dest) in hops {
        seq.unsubscribe_port(sender, dest)?;
    }
    Ok(result?)
}

fn run(seq: &Seq, queue: i32, port: i32) -> alsa::Result<()> {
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
    measure(seq, queue, port, true)?;
    measure(seq, queue, port, false)
}

/// Sends all events with one method and prints its two table rows.
fn measure(seq: &Seq, queue: i32, port: i32, scheduled: bool) -> alsa::Result<()> {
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
            ev.schedule_real(queue, false, due(k));
            seq.event_output(&mut ev)?;
            if k % BATCH == BATCH - 1 {
                seq.drain_output()?;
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
