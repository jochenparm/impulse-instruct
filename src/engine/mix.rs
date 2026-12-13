//! What the callback mixes: the plan the supervisor sends it, the delay
//! lines that keep every path equally late, and how one chain of plugins
//! runs for one block.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use km_ipc::handover::{
    chain_idle, finish_cycle, resume_cycle, start_cycle, write_events, write_transport,
};
use km_ipc::shm::{
    Chain, EV_CC, EV_CHANNEL_PRESSURE, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND,
    EV_POLY_PRESSURE, EV_PROGRAM_CHANGE, Event, MAX_FRAMES, TAIL, Transport, release_channel,
};

use super::listen::ListenRing;
use super::meter::Meter;
use super::params::Parameters;
use super::pcm::PcmRing;
use super::routing::{Key, Node};
use super::{StripStatus, automation};
use crate::model::routing::Msg;
use crate::model::{BusId, InsertId, TrackId};
use crate::sequencer::render::{EventKind, OutEvent, audio::Voice};

fn align_input(
    delay: &mut automation::Lag<[f32; 2]>,
    buffer: &mut [[f32; MAX_FRAMES]; 2],
    frames: usize,
) {
    let [l, r] = buffer;
    for (a, b) in l[..frames].iter_mut().zip(&mut r[..frames]) {
        [*a, *b] = delay.next(Some([*a, *b])).unwrap_or_default();
    }
}

/// One plugin of a chain, as the callback runs it.
pub struct Stage {
    pub helper_instance: u64,
    /// Its place in the chain's shared memory, fixed while its helper lives.
    pub slot: usize,
    /// Its controls, drained into its events every block.
    pub parameters: Arc<Parameters>,
    /// Which insert it is; `None` for an instrument.
    pub insert: Option<InsertId>,
    pub(super) before: usize,
    pub(super) controls: automation::ParameterDelay,
    pub(super) key: Option<usize>,
}

/// Plugins in helper processes that run one after another through one
/// block of shared memory.
pub struct ChainPlan {
    pub chain: Arc<Chain>,
    /// The stages the signal passes, in order; bypassed and stopped ones
    /// are left out.
    pub stages: Vec<Stage>,
    pub status: Arc<StripStatus>,
    /// Additional delay before the first audio effect if a key arrives later.
    pub(super) hold: Option<automation::Lag<[f32; 2]>>,
}

/// A stereo delay line for delay compensation, read at two points.
pub struct Delay {
    ring: [Vec<f32>; 2],
    write: usize,
    /// Frames to the near and the far output.
    pub near: usize,
    pub far: usize,
}

impl Delay {
    pub fn new(near: usize, far: usize) -> Delay {
        let len = (near.max(far) + MAX_FRAMES).next_power_of_two();
        Delay {
            ring: [vec![0.0; len], vec![0.0; len]],
            write: 0,
            near,
            far,
        }
    }

    /// Whether `other` delays the same, so it can take over this line's
    /// contents.
    fn same(&self, other: &Delay) -> bool {
        (self.near, self.far, self.ring[0].len()) == (other.near, other.far, other.ring[0].len())
    }

    /// Write `input`, and read the same frames back `near` and `far` frames
    /// late.
    pub(super) fn run(&mut self, input: [&[f32]; 2], near: [&mut [f32]; 2], far: [&mut [f32]; 2]) {
        let mask = self.ring[0].len() - 1;
        let frames = input[0].len();
        for (((ring, input), near), far) in self.ring.iter_mut().zip(input).zip(near).zip(far) {
            for i in 0..frames {
                let at = (self.write + i) & mask;
                ring[at] = input[i];
                near[i] = ring[(at + mask + 1 - self.near) & mask];
                far[i] = ring[(at + mask + 1 - self.far) & mask];
            }
        }
        self.write = (self.write + frames) & mask;
    }

    /// Add this block to the parent at the offset that aligns its members.
    /// This tap is never later than the existing master and stem tap.
    pub(super) fn sum_into(&self, input: &mut Input, delay: usize, frames: usize) {
        let Input::Group(sum) = input else {
            unreachable!("only groups sum members")
        };
        let len = self.ring[0].len();
        let start = self.write + len - frames - delay;
        for (side, ring) in sum.iter_mut().zip(&self.ring) {
            for (i, sample) in side[..frames].iter_mut().enumerate() {
                *sample += ring[(start + i) & (len - 1)];
            }
        }
    }
}

/// Main input to a track's insert chain.
pub(super) enum Input {
    Instrument,
    External(Arc<PcmRing>),
    Group([Vec<f32>; 2]),
    Audio(Voice),
}

impl Input {
    pub fn clear(&mut self, frames: usize) {
        let channels = match self {
            Self::Group(sum) => sum,
            Self::Audio(voice) => &mut voice.samples,
            _ => return,
        };
        for side in channels {
            side[..frames].fill(0.);
        }
    }

    pub fn read<'a>(&'a self, mono: &'a mut [f32]) -> Option<[&'a [f32]; 2]> {
        match self {
            Self::Instrument => None,
            Self::External(ring) => {
                ring.read_into(mono);
                Some([mono, mono])
            }
            Self::Group([l, r])
            | Self::Audio(Voice {
                samples: [l, r], ..
            }) => Some([&l[..mono.len()], &r[..mono.len()]]),
        }
    }
}

pub(super) struct GroupSend {
    pub group: usize,
    pub delay: usize,
}

/// A track: its instrument and inserts, its fader, its sends.
pub struct Strip {
    pub track: TrackId,
    pub(super) owner: Arc<()>,
    /// Its instrument and inserts; `None` for sound from outside the
    /// plugins with no insert running.
    pub chain: Option<ChainPlan>,
    /// Mute and solo apply before delay compensation, independently of the fader.
    pub audible: bool,
    pub mix: crate::model::StripMix,
    pub(super) fader: automation::Lag<[f32; 2]>,
    pub(super) levels: automation::Sends,
    /// Frames from note onset to the signal at this fader.
    pub latency: usize,
    /// Left and right linear gains after the chain (fader and pan).
    pub gains: [f32; 2],
    /// Each send names a bus's place in [`MixPlan::buses`] and a linear level.
    pub post_sends: Vec<(usize, f32)>,
    pub pre_sends: Vec<(usize, f32)>,
    /// Keep the pre-fader signal aligned even while a send is set to Post,
    /// so switching the tap does not introduce a gap.
    pub pre_delay: Option<Delay>,
    /// Near: to the sends; far: to the master.
    pub delay: Delay,
    /// Where to keep what it sounds like after its fader.
    pub listen: Option<Arc<ListenRing>>,
    pub(super) input: Input,
    pub(super) parent: Option<GroupSend>,
    pub(super) keys: Vec<usize>,
    /// Where to keep what it adds to the master (delay-compensated).
    pub stem: Option<Arc<ListenRing>>,
    /// Its level after its fader.
    pub meter: Option<Arc<Meter>>,
}

impl automation::Lag<[f32; 2]> {
    pub(super) fn apply_gain(
        &mut self,
        base: crate::model::StripMix,
        gains: [f32; 2],
        source: [&[f32]; 2],
        post: &mut [Vec<f32>; 2],
        lanes: automation::Track<'_>,
    ) {
        use crate::model::LaneTarget;

        let volume = lanes.line(LaneTarget::Volume);
        let pan = lanes.line(LaneTarget::Pan);
        if volume.active() || pan.active() || self.pending() {
            for (i, (&left, &right)) in source[0].iter().zip(source[1]).enumerate() {
                let automated = match (volume.value(i), pan.value(i)) {
                    (None, None) => None,
                    (gain, pan) => Some(
                        crate::model::StripMix {
                            gain: gain.unwrap_or(base.gain),
                            pan: pan.unwrap_or(base.pan),
                            ..base
                        }
                        .channel_gains(false),
                    ),
                };
                let [l, r] = self.next(automated).unwrap_or(gains);
                post[0][i] = left * l;
                post[1][i] = right * r;
            }
        } else {
            for c in 0..2 {
                for (p, s) in post[c].iter_mut().zip(source[c]) {
                    *p = s * gains[c];
                }
            }
        }
    }
}

/// A bus: what tracks send it, through its inserts and fader.
pub struct BusStrip {
    pub bus: BusId,
    /// `None` when no insert of it runs.
    pub chain: Option<ChainPlan>,
    pub gains: [f32; 2],
    /// Near and far alike: to the master.
    pub delay: Delay,
    /// Where to keep what it sounds like after its fader.
    pub listen: Option<Arc<ListenRing>>,
    /// Where to keep what it adds to the master (delay-compensated).
    pub stem: Option<Arc<ListenRing>>,
    /// Its level after its fader.
    pub meter: Option<Arc<Meter>>,
    /// What the tracks send it this block.
    pub(super) input: [Vec<f32>; 2],
    pub(super) keys: Vec<usize>,
    /// Buses feeding another strip may run before the last track.
    pub(super) advance: usize,
}

impl BusStrip {
    pub(super) fn feed(
        buses: &mut [Self],
        sends: &[(usize, f32)],
        levels: &mut automation::Sends,
        source: [&[f32]; 2],
        history: Option<&Delay>,
        lanes: automation::Track<'_>,
    ) {
        for &(at, level) in sends {
            let Some(bus) = buses.get_mut(at) else {
                continue;
            };
            let amount = lanes.line(crate::model::LaneTarget::Send { bus: bus.bus });
            if bus.advance > 0 {
                // All senders are scheduled before this bus. Their history
                // reaches as far as the regular (latest track) send tap.
                let line = history.expect("advanced return has an earlier sender");
                let len = line.ring[0].len();
                let start = line.write + len - source[0].len() - (line.near - bus.advance);
                let lag = levels.get_mut(&bus.bus).unwrap();
                for i in 0..source[0].len() {
                    let level = lag.next(amount.value(i)).unwrap_or(level);
                    for c in 0..2 {
                        bus.input[c][i] += line.ring[c][(start + i) & (len - 1)] * level;
                    }
                }
            } else if let Some(lag) = levels.get_mut(&bus.bus)
                && (amount.active() || lag.pending())
            {
                for (i, (&left, &right)) in source[0].iter().zip(source[1]).enumerate() {
                    let level = lag.next(amount.value(i)).unwrap_or(level);
                    bus.input[0][i] += left * level;
                    bus.input[1][i] += right * level;
                }
            } else {
                for (input, channel) in bus.input.iter_mut().zip(source) {
                    for (b, s) in input.iter_mut().zip(channel) {
                        *b += s * level;
                    }
                }
            }
        }
    }

    pub fn new(bus: BusId, chain: Option<ChainPlan>, gains: [f32; 2], delay: Delay) -> BusStrip {
        BusStrip {
            bus,
            chain,
            gains,
            delay,
            keys: Vec::new(),
            advance: 0,
            listen: None,
            stem: None,
            meter: None,
            input: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
        }
    }
}

/// The master's inserts and gain, before the safety limiter.
pub struct MasterStrip {
    pub chain: Option<ChainPlan>,
    pub gain: f32,
    /// Where to keep what is heard, after the safety limiter.
    pub listen: Option<Arc<ListenRing>>,
    /// The level of what is heard.
    pub meter: Option<Arc<Meter>>,
}

/// Everything the callback mixes; replaced whole by the supervisor.
pub struct MixPlan {
    /// Kept through the callback's last use of this plan. The supervisor can
    /// take over an omitted insert's parameter delivery once its last plan retires.
    pub(super) lifetime: Arc<()>,
    pub(super) positions: automation::Positions,
    pub strips: Vec<Strip>,
    pub(super) audio: BTreeMap<TrackId, usize>,
    /// Each layer can run in parallel once the preceding layers have finished.
    pub(super) layers: Vec<Vec<Node>>,
    pub(super) keys: Vec<Key>,
    pub buses: Vec<BusStrip>,
    pub master: MasterStrip,
    /// Frames between a note going in and its sound leaving the mix.
    pub latency: usize,
    /// Of those, the master's own inserts'.
    pub master_latency: usize,
    /// Which project it mixes ([`View::epoch`](crate::conductor::View::epoch)).
    pub epoch: u64,
}

impl Default for MixPlan {
    fn default() -> Self {
        MixPlan {
            lifetime: Arc::default(),
            positions: Default::default(),
            strips: Vec::new(),
            audio: BTreeMap::new(),
            layers: Vec::new(),
            keys: Vec::new(),
            buses: Vec::new(),
            master: MasterStrip {
                chain: None,
                gain: 1.0,
                listen: None,
                meter: None,
            },
            latency: 0,
            master_latency: 0,
            epoch: 0,
        }
    }
}

impl MixPlan {
    /// Take over the contents of `old`'s delay lines that delay the same,
    /// so a new plan (a moved fader, say) does not click; a plan of
    /// another project keeps nothing of the one before.  Swaps buffers:
    /// allocates nothing.
    pub fn adopt(&mut self, old: &mut MixPlan) {
        if self.epoch > old.epoch {
            // The source plan may already be gone when its last key-up arrives.
            for strip in &self.strips {
                if let Some(chain) = &strip.chain
                    && old.strips.iter().any(|o| o.track == strip.track)
                {
                    chain.status.reset_notes.store(true, Ordering::Relaxed);
                }
            }
        }
        if self.epoch != old.epoch {
            return;
        }
        for key in &mut self.keys {
            key.adopt(&mut old.keys);
        }
        for strip in &mut self.strips {
            let Some(before) = old.strips.iter_mut().find(|o| o.track == strip.track) else {
                continue;
            };
            // Cold history can retain an instrument even when it recreates its track.
            if let Some(new) = &strip.chain {
                new.inherit_midi_reset(before.chain.as_ref());
            }
            if !Arc::ptr_eq(&strip.owner, &before.owner) {
                continue;
            }
            if let (Input::Audio(new), Input::Audio(old)) = (&mut strip.input, &mut before.input) {
                new.adopt(old);
            }
            if let Some(new) = &mut strip.chain {
                new.adopt(before.chain.as_mut());
            }
            strip.fader.adopt(&mut before.fader);
            for (bus, level) in &mut strip.levels {
                if let Some(old) = before.levels.get_mut(bus) {
                    level.adopt(old);
                }
            }
            if before.delay.same(&strip.delay) {
                std::mem::swap(&mut strip.delay, &mut before.delay);
            }
            if let (Some(a), Some(b)) = (&mut strip.pre_delay, &mut before.pre_delay)
                && a.same(b)
            {
                std::mem::swap(a, b);
            }
        }
        for bus in &mut self.buses {
            let mut before = old.buses.iter_mut().find(|o| o.bus == bus.bus);
            if let Some(new) = &mut bus.chain {
                new.adopt(before.as_deref_mut().and_then(|b| b.chain.as_mut()));
            }
            if let Some(before) = before.filter(|o| o.delay.same(&bus.delay)) {
                std::mem::swap(&mut bus.delay, &mut before.delay);
            }
        }
    }
}

/// What one block hands every chain.
pub(super) struct Cycle<'a> {
    pub number: u32,
    pub transport: Transport,
    pub deadline: Instant,
    pub frames: usize,
    pub events: &'a [OutEvent],
}

impl ChainPlan {
    pub(super) fn align(&mut self, track_input: Option<usize>, hold: usize) {
        if hold > 0 {
            self.hold = Some(automation::Lag::new(hold));
        }
        // Only tracks receive scheduled parameter events.
        let Some(input) = track_input else { return };
        let first = self.midi_path().len();
        for stage in &mut self.stages[first..] {
            stage.controls = automation::ParameterDelay::new(input + hold + stage.before);
        }
    }

    fn adopt(&mut self, old: Option<&mut Self>) {
        let Some(old) = old else { return };
        for stage in &mut self.stages {
            if let Some(prior) = old
                .stages
                .iter_mut()
                .find(|s| s.helper_instance == stage.helper_instance)
            {
                stage.controls.adopt(&mut prior.controls);
            }
        }
        if let Some(delay) = &mut self.hold
            && self
                .stages
                .iter()
                .map(|s| s.helper_instance)
                .eq(old.stages.iter().map(|s| s.helper_instance))
            && let Some(previous) = &mut old.hold
        {
            delay.adopt(previous);
        }
    }

    fn inherit_midi_reset(&self, old: Option<&Self>) {
        // A release through a changed MIDI path may reach a different
        // key. Also keep a pending reset through a plan rebuild.
        let a: &[Stage] = old.map_or(&[], ChainPlan::midi_path);
        let b = self.midi_path();
        // A bypassed synth kept its helper and may have missed key-ups.
        let changed = (a.is_empty() || a.len() > 1 || b.len() > 1)
            && !a
                .iter()
                .map(|s| s.helper_instance)
                .eq(b.iter().map(|s| s.helper_instance));
        let pending = old.is_some_and(|c| c.status.reset_notes.load(Ordering::Relaxed))
            && a.last()
                .zip(b.last())
                .is_some_and(|(a, b)| a.helper_instance == b.helper_instance);
        if changed || pending {
            self.status.reset_notes.store(true, Ordering::Relaxed);
        }
    }

    /// The MIDI effects and the instrument. A bus or audio feed has neither.
    fn midi_path(&self) -> &[Stage] {
        self.stages
            .iter()
            .position(|s| s.insert.is_none())
            .map_or(&[], |i| &self.stages[..=i])
    }

    /// Run the chain for one block: `track`'s notes to its instrument, its
    /// automation and controls to each stage, `input` (if given) into the
    /// first stage.  The stereo buffer holding the output, or `None` when
    /// the chain is still busy, late, or out of time.
    pub(super) fn run(
        &mut self,
        track: Option<TrackId>,
        input: Option<[&[f32]; 2]>,
        cycle: &Cycle<'_>,
        keys: &[Key],
        scratch: &mut Vec<Event>,
    ) -> Option<usize> {
        self.start(track, input, cycle, keys, scratch);
        self.finish(track, cycle, keys, scratch)
    }

    /// The first half of [`run`](Self::run): hand the chain its block and
    /// return at once, so that chains on other cores run side by side.
    /// Whether it started.
    pub(super) fn start(
        &mut self,
        track: Option<TrackId>,
        input: Option<[&[f32]; 2]>,
        cycle: &Cycle<'_>,
        keys: &[Key],
        scratch: &mut Vec<Event>,
    ) -> bool {
        let last = self.status.started.load(Ordering::Relaxed);
        if !chain_idle(&self.chain, last) {
            // Still busy with an earlier block: it stays silent.
            self.status.late();
            return false;
        }
        let Some(first) = self.stages.first().map(|stage| stage.slot) else {
            return false;
        };
        if Instant::now() >= cycle.deadline {
            // Out of time because of other chains: skipped, not late.
            return false;
        }
        let midi_len = self.midi_path().len();
        let end = if midi_len != 0 && self.hold.is_some() {
            midi_len
        } else {
            self.stages.len()
        };
        self.prepare(0..end, track, cycle, keys, scratch);
        if midi_len == 0 {
            // SAFETY: as above, the app owns the buffers while it is idle.
            let buffer = unsafe { &mut *self.chain.buffer_ptr(0) };
            if let Some([left, right]) = input {
                buffer[0][..cycle.frames].copy_from_slice(&left[..cycle.frames]);
                buffer[1][..cycle.frames].copy_from_slice(&right[..cycle.frames]);
            } else {
                // With the instrument off, let the inserts ring out over silence.
                for channel in buffer.iter_mut() {
                    channel[..cycle.frames].fill(0.);
                }
            }
            if let Some(delay) = &mut self.hold {
                align_input(delay, buffer, cycle.frames);
            }
        }
        // SAFETY: as above.
        unsafe { write_transport(&self.chain, cycle.transport) };
        self.status.started.store(cycle.number, Ordering::Relaxed);
        start_cycle(&self.chain, cycle.number, first);
        true
    }

    // Only drain controls for helpers we are about to wake. A late
    // instrument may prevent the audio effects from running this cycle.
    fn prepare(
        &mut self,
        range: std::ops::Range<usize>,
        track: Option<TrackId>,
        cycle: &Cycle<'_>,
        keys: &[Key],
        scratch: &mut Vec<Event>,
    ) {
        let midi_len = self.midi_path().len();
        let reset = range.start == 0
            && midi_len != 0
            && self.status.reset_notes.swap(false, Ordering::Relaxed);
        let first = range.start;
        let mut stages = self.stages[range].iter_mut().enumerate().peekable();
        while let Some((index, stage)) = stages.next() {
            let k = first + index;
            let words = &self.chain.stages[stage.slot];
            if let Some(key) = stage.key {
                // SAFETY: the segment is idle. No stage can wake
                // until both input channels have been written.
                let target = unsafe { &mut *words.key_ptr() };
                for (out, signal) in target.iter_mut().zip(&keys[key].block) {
                    out[..cycle.frames].copy_from_slice(&signal[..cycle.frames]);
                }
            }
            // Only the first stage hears the scheduled notes. Each later
            // stage gets its predecessor's output plus its own controls.
            let accepts_notes = k == 0 && midi_len != 0;
            words
                .midi_effect
                .store(u32::from(k + 1 < midi_len), Ordering::Relaxed);
            // The k-th stage reads buffer k % 2 and writes the other one.
            words.io.store((k % 2) as u32, Ordering::Relaxed);
            let next = stages.peek().map_or(TAIL, |(_, n)| n.slot as u32);
            words.next.store(next, Ordering::Relaxed);
            scratch.clear();
            let retire = reset && k < midi_len;
            words
                .reset_notes
                .store(u32::from(retire), Ordering::Relaxed);
            if retire {
                // The sequencer uses channel 0. Only the receiving helper
                // knows which additional channels the preceding effects used.
                scratch.extend(release_channel(0, u128::MAX));
            }
            let prefix = scratch.len();
            let incoming = cycle.events.iter().filter(|e| Some(e.track) == track);
            let room = scratch.capacity() - prefix;
            // Only a full adoption block needs a second pass. Keep releases before
            // attacks before automation in the budget, without reordering playback.
            let mut attacks = room;
            let mut controls = room;
            // Downstream stages receive notes in the separate forward_midi
            // budget. Reserve app-side space for them only at the input.
            let crowded = accepts_notes && prefix != 0 && cycle.events.len() > room;
            if crowded {
                for e in incoming.clone() {
                    if e.kind.is_release() {
                        attacks = attacks.saturating_sub(1);
                        controls = controls.saturating_sub(1);
                    } else if matches!(e.kind, EventKind::NoteOn { .. }) {
                        controls = controls.saturating_sub(1);
                    }
                }
            }
            for e in incoming {
                let event = match e.kind {
                    EventKind::NoteOn { pitch, vel } if accepts_notes => Event {
                        offset: e.frame,
                        kind: EV_NOTE_ON,
                        key: pitch,
                        value: f64::from(vel) / 127.0,
                        ..Event::default()
                    },
                    EventKind::NoteOff { pitch } if accepts_notes => Event {
                        offset: e.frame,
                        kind: EV_NOTE_OFF,
                        key: pitch,
                        ..Event::default()
                    },
                    EventKind::Expression(expression) if accepts_notes => {
                        let seven = |value| f64::from(value) / 127.0;
                        let (kind, key, value) = match expression.message() {
                            Msg::Control {
                                controller, value, ..
                            } => (EV_CC, controller, seven(value)),
                            Msg::PitchBend { value, .. } => {
                                (EV_PITCH_BEND, 0, f64::from(value) / 8192.0)
                            }
                            Msg::ChannelPressure { value, .. } => {
                                (EV_CHANNEL_PRESSURE, 0, seven(value))
                            }
                            Msg::PolyPressure { key, value, .. } => {
                                (EV_POLY_PRESSURE, key, seven(value))
                            }
                            Msg::Program { program, .. } => {
                                (EV_PROGRAM_CHANGE, 0, f64::from(program))
                            }
                            _ => unreachable!("only expressive channel messages enter this event"),
                        };
                        // Live notes play on the instrument's first channel.
                        Event {
                            offset: e.frame,
                            kind,
                            key,
                            value,
                            ..Event::default()
                        }
                    }
                    EventKind::Param { insert, id, value } if insert == stage.insert => Event {
                        offset: e.frame,
                        kind: EV_PARAM,
                        id,
                        value,
                        ..Event::default()
                    },
                    EventKind::ModParam { insert, id, value } if insert == stage.insert => {
                        let Some(value) = stage.parameters.modulated(id, value) else {
                            continue;
                        };
                        Event {
                            offset: e.frame,
                            kind: EV_PARAM,
                            id,
                            value,
                            ..Event::default()
                        }
                    }
                    _ => continue,
                };
                if scratch.len() == scratch.capacity() {
                    break;
                }
                if crowded && !e.kind.is_release() {
                    let budget = if event.kind == EV_NOTE_ON {
                        &mut attacks
                    } else {
                        &mut controls
                    };
                    if *budget == 0 {
                        continue;
                    }
                    *budget -= 1;
                }
                scratch.push(event);
            }
            stage.controls.advance(scratch, cycle.frames);
            stage.parameters.drain_after(scratch, prefix);
            // SAFETY: the segment is idle, so the app owns
            // every stage's events.
            unsafe { write_events(&self.chain, stage.slot, scratch) };
        }
    }

    /// The second half of [`run`](Self::run): wait for the block
    /// [`start`](Self::start) handed the chain, until the cycle's deadline.
    pub(super) fn finish(
        &mut self,
        track: Option<TrackId>,
        cycle: &Cycle<'_>,
        keys: &[Key],
        scratch: &mut Vec<Event>,
    ) -> Option<usize> {
        if self.status.started.load(Ordering::Relaxed) != cycle.number {
            return None;
        }
        if !finish_cycle(
            &self.chain,
            cycle.number,
            Duration::ZERO,
            Some(cycle.deadline),
        ) {
            self.status.late();
            return None;
        }
        let midi_len = self.midi_path().len();
        if midi_len != 0
            && let Some(delay) = &mut self.hold
        {
            // SAFETY: the instrument was the tail. Only the callback owns
            // this buffer until resume_cycle wakes the first audio effect.
            let buffer = unsafe { &mut *self.chain.buffer_ptr(midi_len % 2) };
            align_input(delay, buffer, cycle.frames);
            self.prepare(midi_len..self.stages.len(), track, cycle, keys, scratch);
            if !resume_cycle(&self.chain, cycle.number, self.stages[midi_len].slot)
                || !finish_cycle(
                    &self.chain,
                    cycle.number,
                    Duration::ZERO,
                    Some(cycle.deadline),
                )
            {
                self.status.late();
                return None;
            }
        }
        for stage in &self.stages {
            stage.parameters.block_finished();
        }
        self.status.late_since.store(0, Ordering::Relaxed);
        Some(self.stages.len() % 2)
    }

    /// The stereo buffer the last [`run`](Self::run) wrote.
    ///
    /// # Safety
    /// The chain is idle: `run` returned `index` and nothing started it
    /// since.
    pub(super) unsafe fn output(&self, index: usize) -> &[[f32; MAX_FRAMES]; 2] {
        // SAFETY: the caller guarantees the chain is idle.
        unsafe { &*self.chain.buffer_ptr(index) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Author, Session};
    use crate::engine::supervisor::{Running, RunningStage, mix_plan};
    use crate::engine::{Engine, plan_rings};
    use crate::midi::io::queue_live;
    use km_ipc::client::HelperClient;
    use km_ipc::handover::{block, stage_done, wait_go};

    mod open;

    #[test]
    fn retired_live_route_releases_only_its_mix_plan_on_open() {
        use crate::sequencer::render::compile_playback;

        let track = TrackId(0);
        let source_key = EventKind::NoteOn { pitch: 60, vel: 90 };
        let new_key = EventKind::NoteOn { pitch: 60, vel: 75 };
        let release = EventKind::NoteOff { pitch: 60 };
        let new_release = EventKind::NoteOff { pitch: 64 };
        let event = |kind| OutEvent {
            frame: 0,
            track,
            kind,
        };
        for (plan, already_switched) in [(7, false), (8, false), (7, true), (8, true)] {
            let expected = if plan == 7 {
                &[event(release)][..]
            } else {
                &[event(new_release), event(new_key)][..]
            };
            let (handle, clock, _) =
                crate::conductor::spawn(Default::default(), Box::new(|_| true));
            let shared = handle.shared().clone();
            let mut live = shared.take_live_in().unwrap();
            let (to_midi, mut midi) = rtrb::RingBuffer::new(16);
            let mut engine = Engine::new(48_000., clock, shared, plan_rings().1, to_midi);
            let mut snapshot = compile_playback(&Default::default(), &Default::default(), None);
            snapshot.epoch = 7;
            engine.cur = Some(Box::new(snapshot.clone()));
            engine.plan.epoch = 7;
            assert!(queue_live(&mut live, 7, track, source_key));
            engine.run_block(64, Instant::now());
            assert_eq!(engine.events.as_slice(), &[event(source_key)]);
            assert_eq!(midi.pop().unwrap().kind, source_key);

            // Routing retires the held key, then the new project plays the same pitch.
            snapshot.epoch = 8;
            engine.next = Some(Box::new(snapshot));
            engine.plan.epoch = plan;
            if already_switched {
                engine.run_block(64, Instant::now());
                assert!(engine.events.as_slice().is_empty());
                assert!(midi.pop().is_err());
            }
            assert!(queue_live(&mut live, 7, track, release));
            assert!(queue_live(&mut live, 8, track, new_key));
            assert!(queue_live(&mut live, 8, track, new_release));
            engine.run_block(64, Instant::now());
            assert_eq!(engine.events.as_slice(), expected, "plan {plan}");
            let timed: Vec<_> = std::iter::from_fn(|| midi.pop().ok())
                .map(|e| (e.epoch, e.track, e.kind))
                .collect();
            assert_eq!(
                timed,
                [
                    (7, track, release),
                    (8, track, new_release),
                    (8, track, new_key)
                ]
            );

            engine.plan.epoch = 8;
            engine.run_block(64, Instant::now());
            if plan == 7 {
                assert_eq!(engine.events.as_slice(), &[event(new_key)]);
                assert!(midi.pop().is_err());
                engine.run_block(64, Instant::now());
            }
            assert!(engine.events.as_slice().is_empty());
            assert!(midi.pop().is_err());
            assert!(queue_live(&mut live, 8, track, release));
            engine.run_block(64, Instant::now());
            assert_eq!(engine.events.as_slice(), &[event(release)]);
            let off = midi.pop().unwrap();
            assert_eq!((off.epoch, off.track, off.kind), (8, track, release));
        }
    }

    fn loaded_keys() -> Option<(HelperClient, Session, Running)> {
        use std::os::fd::AsFd;

        use crate::model::{Instrument, Role, StripRef, Track};
        use km_ipc::wire::{Format, Request};

        let (exe, path) = crate::tests::engine_tests::fixtures()?;
        let plugin = "kapellmeister.test.sine";
        let mut helper = HelperClient::spawn(&exe).unwrap();
        helper
            .request(
                Request::Load {
                    format: Format::Clap,
                    path,
                    plugin_id: plugin.into(),
                },
                &[],
            )
            .unwrap();
        let (chain, fd) = Chain::create().unwrap();
        helper.activate(48_000, 128, 0, None, fd.as_fd()).unwrap();

        let track = TrackId(0);
        let mut keys = Track::new(track, "Keys".into(), Role::Lead);
        keys.instrument = Some(Instrument::new(format!("clap:{plugin}")));
        let mut source = Session::default();
        source.project.tracks.push(Arc::new(keys));
        let instrument = Running {
            strip: StripRef::Track { track },
            chain: Arc::new(chain),
            status: Default::default(),
            stages: vec![RunningStage {
                helper_instance: u64::from(helper.pid()),
                insert: None,
                slot: 0,
                key_channels: 0,
                latency: 0,
                parameters: Arc::new(Parameters::new(String::new(), vec![])),
            }],
        };
        Some((helper, source, instrument))
    }

    fn render(engine: &mut Engine) -> f32 {
        let mut out = [0.0; 128];
        engine.process(&mut out, 1, Duration::ZERO);
        assert_eq!(engine.missed, 0, "the instrument must finish every block");
        let delay = engine.delays().0;
        out[delay..].iter().map(|s| s.abs()).fold(0.0, f32::max)
    }

    #[test]
    fn a_loaded_instrument_receives_its_old_live_key_up_after_open() {
        let Some((_helper, source, instrument)) = loaded_keys() else {
            return;
        };
        let track = TrackId(0);
        let mut plan = mix_plan(
            &source.project,
            &[instrument],
            &Default::default(),
            &Default::default(),
        );
        let (handle, clock, _) = crate::conductor::spawn(source, Box::new(|_| true));
        let old = handle.view().epoch();
        plan.epoch = old;
        let mut live = handle.shared().take_live_in().unwrap();
        let (mut supervisor, plans) = plan_rings();
        assert!(supervisor.plans.push(Box::new(plan)).is_ok());
        let (midi, _output) = rtrb::RingBuffer::new(16);
        let timeout = Duration::from_secs(5);
        let mut engine =
            Engine::new(48_000., clock, handle.shared().clone(), plans, midi).with_timeout(timeout);
        let attack = EventKind::NoteOn {
            pitch: 69,
            vel: 100,
        };
        assert!(queue_live(&mut live, old, track, attack));
        assert!(render(&mut engine) > 0.1);

        let new = handle
            .open(
                Session::default(),
                Vec::new(),
                Author::Api,
                "Open replacement",
            )
            .recv_timeout(timeout)
            .unwrap();
        // The snapshot lands before the route's key-up or the supervisor's new plan.
        assert!(
            render(&mut engine) > 0.1,
            "the old instrument is still playing"
        );
        assert_eq!(engine.cur.as_ref().unwrap().epoch, new);
        assert_eq!(engine.plan.epoch, old);

        assert!(queue_live(
            &mut live,
            old,
            track,
            EventKind::NoteOff { pitch: 69 }
        ));
        assert_eq!(
            render(&mut engine),
            0.0,
            "the old instrument must hear its key-up"
        );
        assert_eq!(engine.plan.epoch, old);
        assert!(
            supervisor
                .plans
                .push(Box::new(MixPlan {
                    epoch: new,
                    ..Default::default()
                }))
                .is_ok()
        );
        assert_eq!(render(&mut engine), 0.0);
        assert_eq!(engine.plan.epoch, new);
    }

    #[test]
    #[ignore = "needs the ALSA sequencer"]
    fn opening_a_project_releases_the_live_route_only_on_its_own_mix_plan() {
        use crate::midi::io::MidiRequest;
        use crate::model::routing::{Endpoint, Route, RouteId};
        use crate::model::{Role, Track};

        fn until(mut condition: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(
                    Instant::now() < deadline,
                    "MIDI routing did not become ready"
                );
                std::thread::park_timeout(Duration::from_millis(1));
            }
        }

        for plan_first in [false, true] {
            let track = TrackId(0);
            let keys = Endpoint::Virtual {
                name: format!("Open test keys {plan_first}"),
            };
            let mut source = Session::default();
            source
                .project
                .tracks
                .push(Arc::new(Track::new(track, "Keys".into(), Role::Lead)));
            source.project.routes.push(Route {
                id: RouteId(1),
                from: keys.clone(),
                to: Endpoint::Track { track },
                rules: Vec::new(),
                enabled: true,
            });
            let mut replacement = source.clone();
            replacement.project.routes[0].id = RouteId(2);
            let (handle, clock, _) = crate::conductor::spawn(source, Box::new(|_| true));
            let shared = handle.shared().clone();
            let (to_midi, mut output) = rtrb::RingBuffer::new(16);
            let (mut supervisor, plans) = plan_rings();
            let mut engine = Engine::new(48_000., clock, shared.clone(), plans, to_midi);
            let (_hardware, from_clock) = rtrb::RingBuffer::new(16);
            crate::midi::io::spawn(from_clock, handle.clone());
            until(|| {
                shared
                    .routing()
                    .routes
                    .iter()
                    .any(|r| r.id == RouteId(1) && r.live)
            });

            let old = handle.view().epoch();
            engine.plan.epoch = old;
            let arrive = |msg| {
                shared
                    .midi(MidiRequest::Arrive {
                        from: keys.clone(),
                        msgs: vec![msg],
                        at: None,
                    })
                    .unwrap();
            };
            let press = |velocity| Msg::NoteOn {
                channel: 0,
                key: 67,
                velocity,
            };
            let event = |kind| OutEvent {
                track,
                frame: 0,
                kind,
            };
            let source_key = event(EventKind::from_midi(press(93)).unwrap());
            arrive(press(93));
            until(|| engine.clock.live.peek().is_ok());
            engine.take_messages();
            engine.run_block(64, Instant::now());
            assert_eq!(engine.events.as_slice(), &[source_key]);
            let mut midi_events = || {
                std::iter::from_fn(|| output.pop().ok())
                    .map(|timed| (timed.epoch, timed.track, timed.kind))
                    .collect::<Vec<_>>()
            };
            assert_eq!(midi_events(), [(old, track, source_key.kind)]);

            let new = handle
                .open(replacement, Vec::new(), Author::Api, "Open replacement")
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            until(|| {
                shared
                    .routing()
                    .routes
                    .iter()
                    .any(|r| r.id == RouteId(2) && r.live)
                    && engine.clock.live.peek().is_ok()
                    && engine.clock.from_conductor.peek().is_ok()
            });
            // The replacement plays the same pitch before both queues reach its epoch.
            arrive(press(47));
            until(|| engine.clock.live.slots() == 2);
            let mut publish_plan = || {
                assert!(
                    supervisor
                        .plans
                        .push(Box::new(MixPlan {
                            epoch: new,
                            ..Default::default()
                        }))
                        .is_ok()
                );
            };
            let mut clock_space = None;
            if plan_first {
                // A full clock retirement ring blocks snapshot adoption while the
                // supervisor's independent plan queue can still deliver its plan.
                let (mut full, reader) = rtrb::RingBuffer::new(1);
                assert!(full.push(engine.cur.clone().unwrap()).is_ok());
                engine.clock.retire = full;
                clock_space = Some(reader);
                publish_plan();
            }
            engine.take_messages();
            if plan_first {
                assert!(engine.clock.from_conductor.peek().is_ok());
                assert!(engine.next.is_none());
                assert_eq!(engine.plan.epoch, new);
            } else {
                assert_eq!(engine.next.as_ref().unwrap().epoch, new);
                assert_eq!(engine.plan.epoch, old);
            }
            let off = event(EventKind::NoteOff { pitch: 67 });
            let new_key = event(EventKind::from_midi(press(47)).unwrap());
            let old_release = (old, track, off.kind);
            let new_attack = (new, track, new_key.kind);
            engine.run_block(64, Instant::now());
            if let Some(mut space) = clock_space {
                assert!(engine.events.as_slice().is_empty());
                assert_eq!(midi_events(), [old_release]);
                space.pop().unwrap();
            } else {
                assert_eq!(engine.events.as_slice(), &[off]);
                assert_eq!(midi_events(), [old_release, new_attack]);
                publish_plan();
            }

            // The plugin starts the held replacement key exactly once. MIDI sends
            // it here only when its snapshot also waited for this callback.
            engine.take_messages();
            assert_eq!(engine.plan.epoch, new);
            engine.run_block(64, Instant::now());
            assert_eq!(engine.events.as_slice(), &[new_key]);
            if plan_first {
                assert_eq!(midi_events(), [new_attack]);
            } else {
                assert!(midi_events().is_empty());
            }
            engine.run_block(64, Instant::now());
            assert!(engine.events.as_slice().is_empty());
            assert!(midi_events().is_empty());

            arrive(Msg::NoteOff {
                channel: 0,
                key: 67,
                velocity: 0,
            });
            until(|| engine.clock.live.peek().is_ok());
            engine.run_block(64, Instant::now());
            assert_eq!(engine.events.as_slice(), &[off]);
            assert_eq!(midi_events(), [(new, track, off.kind)]);
        }
    }

    #[test]
    fn expressive_midi_skips_another_projects_mix_plan_during_handover() {
        use crate::sequencer::render::compile_playback;

        let (handle, clock, _) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
        let shared = handle.shared().clone();
        let mut live = shared.take_live_in().unwrap();
        let (to_midi, mut midi) = rtrb::RingBuffer::new(16);
        let mut engine = Engine::new(48_000., clock, shared, plan_rings().1, to_midi);
        let mut snapshot = compile_playback(&Default::default(), &Default::default(), None);
        snapshot.epoch = 7;
        engine.cur = Some(Box::new(snapshot.clone()));
        snapshot.epoch = 8;
        engine.plan.epoch = 8;
        let program = EventKind::from_midi(Msg::Program {
            channel: 0,
            program: 48,
        })
        .unwrap();
        let off = EventKind::NoteOff { pitch: 60 };
        for epoch in [7, 8] {
            for kind in [program, off] {
                assert!(crate::midi::io::queue_live(
                    &mut live,
                    epoch,
                    TrackId(0),
                    kind
                ));
            }
        }
        for epoch in [7, 8] {
            if epoch == 8 {
                engine.next = Some(Box::new(snapshot.clone()));
            }
            engine.run_block(64, Instant::now());
            // Both belong to the snapshot for the hardware clock.
            assert_eq!(midi.pop().unwrap().kind, off);
            let timed = midi.pop().unwrap();
            assert_eq!((timed.epoch, timed.kind), (epoch, program));
            let for_plugin: Vec<_> = engine.events.as_slice().iter().map(|e| e.kind).collect();
            // The replacement instrument receives both messages once its
            // snapshot has arrived, while the hardware received both above.
            if epoch == 8 {
                assert_eq!(for_plugin, [off, program]);
            } else {
                assert!(for_plugin.is_empty());
            }
        }
    }

    fn instrument_chain(before: &[usize]) -> ChainPlan {
        let (chain, _fd) = Chain::create().unwrap();
        let stages = before
            .iter()
            .enumerate()
            .map(|(slot, &before)| Stage {
                before,
                controls: Default::default(),
                key: None,
                helper_instance: slot as u64,
                slot,
                insert: slot.checked_sub(1).map(|id| InsertId(id as u32)),
                parameters: Arc::new(Parameters::new(String::new(), vec![])),
            })
            .collect();
        ChainPlan {
            hold: None,
            chain: Arc::new(chain),
            stages,
            status: Default::default(),
        }
    }

    fn block64(number: u32, events: &[OutEvent]) -> Cycle<'_> {
        Cycle {
            number,
            transport: Transport {
                frames: 64,
                ..Default::default()
            },
            deadline: Instant::now() + Duration::from_secs(2),
            frames: 64,
            events,
        }
    }

    #[test]
    fn automation_follows_the_audio_to_an_effect_after_a_delay_across_plan_adoption() {
        let track = TrackId(7);
        let mut plan = instrument_chain(&[0, 0, 100]);
        plan.align(Some(0), 0);
        let events = [OutEvent {
            frame: 17,
            track,
            kind: EventKind::Param {
                insert: Some(InsertId(1)),
                id: 8,
                value: 0.75,
            },
        }];
        let mut scratch = Vec::with_capacity(64);
        for number in 1..=2 {
            if number == 2 {
                let mut next = instrument_chain(&[0, 0, 100]);
                next.align(Some(0), 0);
                next.adopt(Some(&mut plan));
                plan = next;
            }
            let cycle = block64(number, if number == 1 { &events } else { &[] });
            assert!(plan.start(Some(track), None, &cycle, &[], &mut scratch));
            for slot in 0..3 {
                assert_eq!(
                    wait_go(&plan.chain, slot, 0, Duration::ZERO, Some(cycle.deadline)),
                    Some(number)
                );
                // SAFETY: this test is the sole helper between wait_go and stage_done.
                let events = unsafe { block(&plan.chain, slot) }.events;
                if number == 2 && slot == 2 {
                    assert_eq!(events.len(), 1);
                    let event = events[0];
                    assert_eq!((event.offset, event.id, event.value), (53, 8, 0.75));
                } else {
                    assert!(events.is_empty());
                }
                stage_done(&plan.chain, slot, number);
            }
        }
    }

    #[test]
    fn a_late_synth_cannot_acknowledge_controls_for_an_effect_that_never_ran() {
        use km_ipc::wire::ParamInfo;
        let mut plan = instrument_chain(&[0, 0]);
        plan.align(Some(0), 100);
        let knob = Arc::new(Parameters::new(
            String::new(),
            vec![ParamInfo {
                id: 1,
                min: 0.,
                max: 1.,
                ..Default::default()
            }],
        ));
        plan.stages[1].parameters = knob.clone();
        assert!(knob.preview(1, 0.75));
        knob.project_changed();
        let mut cycle = block64(1, &[]);
        let mut scratch = Vec::with_capacity(64);
        assert!(plan.start(Some(TrackId(7)), None, &cycle, &[], &mut scratch));
        assert_eq!(
            wait_go(&plan.chain, 0, 0, Duration::ZERO, Some(cycle.deadline)),
            Some(1)
        );
        cycle.deadline = Instant::now();
        assert_eq!(
            plan.finish(Some(TrackId(7)), &cycle, &[], &mut scratch),
            None
        );
        stage_done(&plan.chain, 0, 1);
        assert_eq!(plan.chain.stages[1].go.load(Ordering::Acquire), 0);
        // Powering down the effect still needs to deliver its pending knob.
        let mut delivered = Vec::new();
        knob.deliver_inactive(|values| {
            delivered = values;
            Ok(())
        })
        .unwrap();
        assert_eq!(delivered, [(1, 0.75)]);
        assert!(knob.project_applied());
    }

    #[test]
    fn expressive_midi_reaches_the_instrument_stage_in_plugin_units() {
        let track = TrackId(7);
        // A nonzero source channel follows live notes onto instrument channel zero.
        let inputs = [
            (&[0xBA, 1, 115][..], EV_CC, 1, 115. / 127.),
            (&[0xEA, 0, 0], EV_PITCH_BEND, 0, -1.),
            (&[0xEA, 127, 127], EV_PITCH_BEND, 0, 8191. / 8192.),
            (&[0xDA, 66], EV_CHANNEL_PRESSURE, 0, 66. / 127.),
            (&[0xAA, 43, 92], EV_POLY_PRESSURE, 43, 92. / 127.),
            (&[0xCA, 14], EV_PROGRAM_CHANGE, 0, 14.),
        ];
        let events: Vec<_> = inputs
            .iter()
            .enumerate()
            .map(|(i, &(bytes, ..))| OutEvent {
                frame: i as u32,
                track,
                kind: EventKind::from_midi(Msg::from_bytes(bytes).unwrap()).unwrap(),
            })
            .collect();
        let mut plan = instrument_chain(&[0, 0]);
        let cycle = block64(1, &events);
        assert!(plan.start(Some(track), None, &cycle, &[], &mut Vec::with_capacity(64)));
        for slot in 0..2 {
            assert_eq!(
                wait_go(&plan.chain, slot, 0, Duration::ZERO, Some(cycle.deadline)),
                Some(1)
            );
            // SAFETY: this test is the sole helper for each stage, between wait_go and stage_done.
            let events = unsafe { block(&plan.chain, slot) }.events;
            if slot == 0 {
                let expected = inputs.map(|(_, kind, key, value)| (kind, key, value));
                let got: Vec<_> = events
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        assert_eq!((e.offset, e.chan), (i as u32, 0));
                        (e.kind, e.key, e.value)
                    })
                    .collect();
                assert_eq!(got, expected);
            } else {
                assert!(events.is_empty());
            }
            stage_done(&plan.chain, slot, 1);
        }
    }
}
