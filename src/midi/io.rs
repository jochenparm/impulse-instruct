//! The MIDI output thread: takes timed note events from the clock and
//! schedules them on the ALSA queue for each track's port and channel.

use std::collections::HashMap;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtrb::Consumer;

use super::alsa_out::{Addr, Message, SeqOut};
use crate::clock::Timed;
use crate::conductor::Handle;
use crate::model::TrackId;
use crate::sequencer::render::EventKind;

/// How often an unknown port name may trigger a new scan of the ports.
const RESCAN: Duration = Duration::from_secs(1);

/// A port others can send to: its "client:port" name and address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub addr: Addr,
}

/// Every sequencer port that takes MIDI from other clients, except
/// `skip_client`'s own.
pub fn scan(skip_client: Option<i32>) -> Result<Vec<Port>, String> {
    use alsa::seq::{ClientIter, PortCap, PortIter, Seq};
    let seq = Seq::open(None, Some(alsa::Direction::Playback), false).map_err(|e| e.to_string())?;
    let mut ports = Vec::new();
    for client in ClientIter::new(&seq) {
        if Some(client.get_client()) == skip_client {
            continue;
        }
        let client_name = client.get_name().unwrap_or_default().to_string();
        for port in PortIter::new(&seq, client.get_client()) {
            let caps = port.get_capability();
            if !caps.contains(PortCap::WRITE | PortCap::SUBS_WRITE)
                || caps.contains(PortCap::NO_EXPORT)
            {
                continue;
            }
            ports.push(Port {
                name: format!("{client_name}:{}", port.get_name().unwrap_or_default()),
                addr: Addr {
                    client: port.get_client(),
                    port: port.get_port(),
                },
            });
        }
    }
    Ok(ports)
}

/// The address `name` stands for among `ports`: "client:port" exactly,
/// a client name alone (its first port), or numbers like "14:0".
pub fn find_port(ports: &[Port], name: &str) -> Option<Addr> {
    if let Some((c, p)) = name.split_once(':')
        && let (Ok(client), Ok(port)) = (c.trim().parse(), p.trim().parse())
    {
        return Some(Addr { client, port });
    }
    let exact = ports.iter().find(|p| p.name.eq_ignore_ascii_case(name));
    let by_client = || {
        ports.iter().find(|p| {
            p.name
                .split_once(':')
                .is_some_and(|(client, _)| client.eq_ignore_ascii_case(name))
        })
    };
    exact.or_else(by_client).map(|p| p.addr)
}

/// Where an event goes and as what.  A note-on goes to the track's current
/// destination (if any) and is remembered; its note-off follows it there
/// even if the track's output changed meanwhile.
pub fn route(
    sounding: &mut HashMap<(TrackId, u8), (Addr, u8)>,
    track: TrackId,
    kind: EventKind,
    dest: Option<(Addr, u8)>,
) -> Option<(Addr, Message)> {
    match kind {
        EventKind::NoteOn { pitch, vel } => {
            let (addr, channel) = dest?;
            sounding.insert((track, pitch), (addr, channel));
            Some((
                addr,
                Message::NoteOn {
                    channel,
                    pitch,
                    vel,
                },
            ))
        }
        EventKind::NoteOff { pitch } => {
            let (addr, channel) = sounding.remove(&(track, pitch))?;
            Some((addr, Message::NoteOff { channel, pitch }))
        }
        // Plugin parameters do not go out as MIDI.
        EventKind::Param { .. } => None,
    }
}

/// The queue time of real instant `due`, given one moment read on both
/// clocks.  Instants before the queue started map to its start.
pub fn queue_time(origin: (Instant, Duration), due: Instant) -> Duration {
    let (instant, queue) = origin;
    match due.checked_duration_since(instant) {
        Some(later) => queue + later,
        None => queue.saturating_sub(instant - due),
    }
}

struct Output {
    out: SeqOut,
    origin: (Instant, Duration),
    ports: Vec<Port>,
    scanned: Option<Instant>,
    sounding: HashMap<(TrackId, u8), (Addr, u8)>,
}

impl Output {
    fn resolve(&mut self, name: &str) -> Option<Addr> {
        if let Some(addr) = find_port(&self.ports, name) {
            return Some(addr);
        }
        if self.scanned.is_some_and(|at| at.elapsed() < RESCAN) {
            return None;
        }
        self.scanned = Some(Instant::now());
        match scan(Some(self.out.addr().client)) {
            Ok(ports) => self.ports = ports,
            Err(e) => log::warn!("MIDI: cannot list ports: {e}"),
        }
        let found = find_port(&self.ports, name);
        if found.is_none() {
            log::warn!("MIDI: no port \"{name}\"");
        }
        found
    }
}

/// Run the MIDI output on its own thread.  Without an ALSA sequencer the
/// thread logs why and discards events.
pub fn spawn(mut events: Consumer<Timed>, handle: Handle) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("midi-out".into())
        .spawn(move || {
            let out = match SeqOut::open("Kapellmeister") {
                Ok(out) => out,
                Err(e) => {
                    log::warn!("MIDI output unavailable: {e}");
                    loop {
                        while events.pop().is_ok() {}
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            };
            let origin = (Instant::now(), out.now().unwrap_or_default());
            log::info!(
                "MIDI output: sequencer client {} port {}",
                out.addr().client,
                out.addr().port
            );
            let mut output = Output {
                out,
                origin,
                ports: Vec::new(),
                scanned: None,
                sounding: HashMap::new(),
            };
            loop {
                let view = handle.view();
                let mut sent = false;
                while let Ok(ev) = events.pop() {
                    let dest = view
                        .session
                        .project
                        .track(ev.track)
                        .and_then(|t| t.midi_out.clone())
                        .and_then(|m| Some((output.resolve(&m.port)?, m.channel)));
                    if let Some((addr, message)) =
                        route(&mut output.sounding, ev.track, ev.kind, dest)
                    {
                        let at = queue_time(output.origin, ev.due);
                        if let Err(e) = output.out.send(addr, at, message) {
                            log::warn!("MIDI: {e}");
                        }
                        sent = true;
                    }
                }
                if sent && let Err(e) = output.out.drain() {
                    log::warn!("MIDI: {e}");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .expect("failed to spawn the MIDI output thread")
}
