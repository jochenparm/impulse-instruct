//! ALSA thread lifecycle, clock transport and delivery of timed track events.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtrb::Consumer;

use super::{
    Addr, Client, ClockSource, Dir, EventKind, Handle, MidiRequest, Msg, Output, PortInfo, Project,
    RouterStatus, Routing, Shared, Sounding, Table, Tap, TrackId, arrival, queue_time, scan_ports,
    track_controls::TrackControls, track_notes_in, track_output,
};
use crate::clock::Timed;
use crate::midi::{
    clock_sync::Motion,
    modulation,
    monitor::{Flow, NamedTap, Observed},
    seq::Input,
};

/// Taps the MIDI thread can hand the monitor before it drains them.
const TAPS: usize = 8192;

impl Routing {
    pub(super) fn receive_clock(&mut self, handle: &Handle, from: Addr, at: Instant, msg: Msg) {
        if self.clock_in != Some(from) {
            return;
        }
        let change = self
            .follower
            .receive(at, msg, handle.shared().clock.anchor());
        if let Some(bpm) = change.tempo {
            handle.external_tempo(ClockSource::Midi, Some(bpm));
        }
        match change.transport {
            Some(Motion::Play(tick)) => {
                handle.external_transport_in(self.epoch, ClockSource::Midi, Some(tick))
            }
            Some(Motion::Stop) => handle.external_transport_in(self.epoch, ClockSource::Midi, None),
            None => {}
        }
    }

    pub(super) fn queue_clock(
        &mut self,
        client: &Client,
        to: Addr,
        origin: (Instant, Duration),
        due: Instant,
        msg: Msg,
    ) {
        match client.send_at(to, queue_time(origin, due), msg) {
            Ok(()) => self.tap(due, Dir::Out, to, msg),
            Err(e) => log::debug!("MIDI clock: {e}"),
        }
    }

    fn drive_clock(&mut self, handle: &Handle, output: &Output) -> bool {
        let now = Instant::now();
        if self.follower.expired(now) {
            handle.clock_lost(ClockSource::Midi);
        }
        let (Some(to), Some(mut anchor)) = (self.clock_out, handle.shared().clock.anchor()) else {
            return false;
        };
        let view = handle.view();
        let whole_tick = anchor.tick.floor().max(0.0) as u64;
        if let Some(song_tick) = view.timeline_position(whole_tick) {
            // The block's end moves with it: a wrap inside it shows as a jump.
            let shift = song_tick as f64 + anchor.tick.fract() - anchor.tick;
            anchor.tick += shift;
            if let Some(course) = &mut anchor.end {
                course.shift(shift);
            }
        }
        let mut sender = std::mem::take(&mut self.clock_sender);
        let mut queued = false;
        sender.schedule(now, anchor, |at, msg| {
            self.queue_clock(&output.out, to, output.origin, at, msg);
            queued = true;
        });
        self.clock_sender = sender;
        queued
    }
}

/// Drain the MIDI thread's taps into the monitor until the thread ends.
fn spawn_monitor(mut drained: Consumer<NamedTap>, shared: Arc<Shared>) {
    let drain = move || {
        let mut batch = Vec::new();
        while !drained.is_abandoned() || !drained.is_empty() {
            while let Ok(tap) = drained.pop() {
                batch.push(tap);
            }
            if !batch.is_empty() {
                shared.monitor.push_named(batch.drain(..));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let spawned = std::thread::Builder::new()
        .name("midi-monitor".into())
        .spawn(drain);
    if let Err(e) = spawned {
        log::warn!("MIDI monitor unavailable: {e}");
    }
}

/// Without a sequencer no route can run: show them all waiting.
fn publish_offline(shared: &Shared, project: &Project) {
    let tracks: Vec<TrackId> = project.tracks.iter().map(|t| t.id).collect();
    let table = Table::compile(&shared.studio().routes, &project.routes, &[], &tracks, None);
    shared.publish_routing(RouterStatus {
        routes: table.routes,
        ..RouterStatus::default()
    });
}

/// Run the MIDI thread.  Without an ALSA sequencer it logs why and
/// discards events.
pub fn spawn(events: Consumer<Timed>, handle: Handle) -> JoinHandle<()> {
    spawn_with_input(events, handle, None, false)
}

/// Restrict inputs to a chosen keyboard. In a private window, hide other
/// ports in both directions so hotplug cannot move the controls under a press.
pub fn spawn_with_input(
    events: Consumer<Timed>,
    handle: Handle,
    input_source: Option<Addr>,
    private_ports: bool,
) -> JoinHandle<()> {
    start(events, handle, input_source, private_ports, scan_ports)
}

#[cfg(test)]
pub(crate) fn spawn_with_ports(
    events: Consumer<Timed>,
    handle: Handle,
    ports: impl FnMut(Option<i32>) -> Result<Vec<PortInfo>, String> + Send + 'static,
) -> JoinHandle<()> {
    start(events, handle, None, false, ports)
}

fn start(
    mut events: Consumer<Timed>,
    handle: Handle,
    input_source: Option<Addr>,
    private_ports: bool,
    mut ports: impl FnMut(Option<i32>) -> Result<Vec<PortInfo>, String> + Send + 'static,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("midi-io".into())
        .spawn(move || {
            let shared = handle.shared().clone();
            let out = match Client::open("Kapellmeister") {
                Ok(out) => out,
                Err(e) => {
                    log::warn!("MIDI unavailable: {e}");
                    let (taps, _drained) = rtrb::RingBuffer::new(1);
                    let mut routing = Routing::new(taps, handle.clone());
                    loop {
                        while events.pop().is_ok() {}
                        let view = handle.view();
                        if routing.epoch != view.epoch() {
                            routing.take = None;
                            routing.takes = 0;
                            routing.epoch = view.epoch();
                            shared.recording.show(None, 0);
                        }
                        routing.follow_recording(&view);
                        publish_offline(&shared, &view.session.project);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            };
            let origin = (Instant::now(), out.now().unwrap_or_default());
            log::info!(
                "MIDI: sequencer client {} (out port {}, in port {})",
                out.client(),
                out.addr().port,
                out.input_port()
            );
            let inbox = shared.take_midi_inbox();
            let (taps, drained) = rtrb::RingBuffer::new(TAPS);
            spawn_monitor(drained, shared.clone());
            let mut routing = Routing::new(taps, handle.clone());
            let mut controllers = modulation::ControllerOutput::default();
            let mut pending = modulation::Pending::default();
            let mut controls = TrackControls::default();
            let mut sounding = Sounding::new();
            let mut note_epoch = routing.epoch;
            let mut output = Output {
                out,
                origin,
                ports: Vec::new(),
                scanned: None,
            };
            loop {
                output.out.wait(Duration::from_millis(1));
                let previous_epoch = routing.epoch;
                let mut view = routing.current_project(&output, &handle);
                while let Some(input) = output.out.read() {
                    match input {
                        // Addressed messages bypass subscriptions.
                        Input::Midi { from, .. } | Input::SysEx { from, .. }
                            if (private_ports || input_source.is_some())
                                && input_source != Some(from) =>
                        {
                            continue;
                        }
                        Input::Changed => routing.rescan = true,
                        Input::ClientChanged(client) => {
                            routing.rescan |= routing.ports.iter().any(|p| p.client == client);
                        }
                        Input::Removed { client, port } => {
                            // A replacement may already have the same ALSA address by
                            // the next scan. Retire the old notes and subscriptions first.
                            controllers.forget_port(client, port);
                            if let Some(port) = port
                                && let Err(e) = output.out.cancel_output(Addr { client, port })
                            {
                                log::warn!("MIDI: {e}");
                            }
                            controls.forget_port(client, port);
                            sounding.retain(|_, (addr, _)| {
                                addr.client != client || port.is_some_and(|p| p != addr.port)
                            });
                            let before = routing.ports.len();
                            routing.ports.retain(|p| {
                                p.client != client || port.is_some_and(|removed| removed != p.port)
                            });
                            if routing.ports.len() != before {
                                routing.rescan = true;
                                view = handle.view();
                                routing.update(&output, &handle, &view, true);
                                routing.follow_recording(&view);
                            }
                        }
                        Input::SysEx {
                            from,
                            bytes,
                            len,
                            time,
                        } => {
                            let at = time.map_or_else(Instant::now, |t| arrival(output.origin, t));
                            routing.observe(
                                Tap {
                                    at,
                                    dir: Dir::In,
                                    client: from.client,
                                    port: from.port,
                                    msg: Observed::SysEx { sysex_bytes: len },
                                    parameter: None,
                                    profile: routing.profiles.get(&from).cloned(),
                                    sysex: bytes,
                                },
                                Flow::Unrouted,
                            );
                        }
                        Input::Midi {
                            at,
                            from,
                            msg,
                            time,
                        } => {
                            view = routing.current_project(&output, &handle);
                            let when =
                                time.map_or_else(Instant::now, |t| arrival(output.origin, t));
                            if at == output.out.input_port() {
                                routing.receive_clock(&handle, from, when, msg);
                            }
                            routing.arrived(&output.out, at, from, msg, when);
                        }
                    }
                }
                let rescan = std::mem::take(&mut routing.rescan);
                if rescan {
                    match ports(Some(output.out.client())) {
                        Ok(mut ports) => {
                            if private_ports {
                                ports.retain(|p| Some(p.addr()) == input_source);
                            } else if let Some(source) = input_source {
                                ports.retain_mut(|p| {
                                    p.input &= p.addr() == source;
                                    p.input || p.output
                                });
                            }
                            routing.ports = ports;
                        }
                        Err(e) => log::warn!("MIDI: cannot list ports: {e}"),
                    }
                    // Track outputs look their ports up again as well.
                    output.ports.clear();
                    output.scanned = None;
                }
                routing.update(&output, &handle, &view, rescan);
                let mut panic = false;
                while let Some(request) = inbox.as_ref().and_then(|i| i.try_recv().ok()) {
                    view = routing.current_project(&output, &handle);
                    panic |= matches!(request, MidiRequest::Panic);
                    routing.request(&output.out, &handle, request, &mut sounding);
                }
                if previous_epoch != routing.epoch {
                    controllers.reset();
                }
                let mut sent = routing.drive_clock(&handle, &output);
                controls.retire(panic || previous_epoch != view.epoch(), |track| {
                    output.destination(&view.session.project, track)
                });
                sent |= controls.flush(Instant::now(), |due, addr, msg| {
                    output.send_at(&mut routing, due, addr, msg)
                });
                while let Ok(ev) = events.pop() {
                    if matches!(ev.kind, EventKind::ModCc { .. }) {
                        pending.push(ev);
                        continue;
                    }
                    if matches!(ev.kind, EventKind::Expression(_)) && ev.epoch != view.epoch() {
                        continue;
                    }
                    if matches!(
                        ev.kind,
                        EventKind::NoteOn { .. } | EventKind::NoteOff { .. }
                    ) && !track_notes_in(
                        &mut note_epoch,
                        &mut sounding,
                        ev.epoch,
                        |addr, msg| {
                            sent |= output.send_at(&mut routing, ev.due, addr, msg);
                        },
                    ) {
                        continue;
                    }
                    let dest = output.destination(&view.session.project, ev.track);
                    if let EventKind::Expression(expression) = ev.kind
                        && let Some(delivered) = controls.send(
                            ev.track,
                            expression.message(),
                            dest,
                            ev.due,
                            |due, addr, msg| output.send_at(&mut routing, due, addr, msg),
                        )
                    {
                        sent |= delivered;
                    } else if let Some((addr, message)) =
                        track_output(&mut sounding, ev.track, ev.kind, dest)
                    {
                        sent |= output.send_at(&mut routing, ev.due, addr, message);
                    }
                }
                let view = handle.view();
                pending.due(Instant::now(), view.epoch(), |ev| {
                    let EventKind::ModCc { controller, value } = ev.kind else {
                        unreachable!()
                    };
                    let audible = shared.clock.anchor().map_or(&view.session.project, |a| {
                        view.project_at(a.tick_at(ev.due))
                    });
                    let dest = output.destination(audible, ev.track);
                    controllers.update(
                        ev.track,
                        controller,
                        value,
                        dest,
                        |addr, channel, value| {
                            let msg = Msg::Control {
                                channel,
                                controller,
                                value,
                            };
                            let at = queue_time(output.origin, ev.due);
                            match output.out.send_at(addr, at, msg) {
                                Ok(()) => {
                                    routing.tap(ev.due, Dir::Out, addr, msg);
                                    sent = true;
                                    true
                                }
                                Err(e) => {
                                    log::debug!("MIDI controller: {e}");
                                    false
                                }
                            }
                        },
                    );
                });
                if sent && let Err(e) = output.out.drain() {
                    log::warn!("MIDI: {e}");
                }
            }
        })
        .expect("failed to spawn the MIDI thread")
}
