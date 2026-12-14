//! The clock's view of the session, and the block renderer.
//!
//! [`compile_playback`] turns the project and what is playing into a
//! [`PlaybackSnapshot`] off the audio thread.  [`render_block`] runs on it:
//! for one block of audio it emits the note events of every playing track
//! with their sample offsets, and the values of the parameters its clip
//! automates.  It is allocation-free and depends only on its
//! arguments: probability, ratchet and condition are worked out per note
//! from the pass it is on, and note-offs come from a table of sounding notes,
//! so no edit can leave a note hanging.

pub(crate) mod audio;
mod midi;
mod modulation;
mod ordering;
mod pedals;
mod tempo;
mod wheels;

use ordering::Queued;
use tempo::next_tempo_change;
pub use tempo::{bpm_at, pace_at, samples_between};

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::model::routing::Msg;
use crate::model::tempo::{KNOTS, Knot, Pace};
use crate::model::{
    Automation, ClipId, InsertId, MidiLane, MidiPoint, ModTarget, Modulation, Note, PPQ,
    Performance, Project, SIXTEENTH, Tempo, TrackId,
};
use crate::sequencer::prob_hit;

/// Notes that can sound at once across all tracks; more are not started.
pub const MAX_SOUNDING: usize = 512;
const MAX_RELEASES: usize = MAX_SOUNDING + pedals::MAX_PEDALS;

/// One track's playing clip, as the renderer needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackPlay {
    pub track: TrackId,
    pub clip: ClipId,
    /// Loop length in ticks.
    pub len: u32,
    /// Song tick at which the clip's first pass began.
    pub launch: u64,
    /// Length of a linear placement. A live or scene clip keeps playing until replaced.
    pub duration: Option<u32>,
    pub audio: Option<audio::Source>,
    /// Ticks of the clip played before `launch`: a placement's offset.
    pub offset: u32,
    pub notes: Arc<Vec<Note>>,
    pub automation: Arc<Vec<Automation>>,
    pub midi: Arc<BTreeMap<MidiLane, Vec<MidiPoint>>>,
}

/// Everything the renderer reads; replaced whole, never edited in place.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaybackSnapshot {
    pub audition: Option<crate::model::Audition>,
    /// Project identity stamped by the conductor, including while transport is stopped.
    pub epoch: u64,
    pub rev: u64,
    pub tempo: Tempo,
    pub tracks: Vec<TrackPlay>,
    pub modulators: Vec<Modulation>,
    pub song: Option<Arc<super::song::SongPlay>>,
    /// Suppress new MIDI notes and release held notes at the mix change.
    pub muted: std::collections::BTreeSet<TrackId>,
    /// When the renderer switches to this snapshot: at once (`None`), or
    /// when the song position reaches this tick (a bar line).
    pub switch_at: Option<u64>,
    /// Where the playing song changes tempo (song positions), if one plays.
    pub tempo_changes: Arc<Vec<crate::model::TempoChange>>,
    /// Where the playing song changes time signature (its bars), if one plays.
    pub meter_changes: Arc<Vec<crate::model::MeterChange>>,
}

impl PlaybackSnapshot {
    /// The bars as the clock counts song ticks: the playing song's from
    /// where it started, else the project's time signature.
    pub fn bars(&self) -> crate::model::Meter<'_> {
        let meter = crate::model::Meter {
            num: self.tempo.num,
            den: self.tempo.den,
            changes: &self.meter_changes,
            start: 0,
            cycle: None,
        };
        self.song.as_ref().map_or(meter, |song| song.bars(meter))
    }

    /// The bar song tick `tick` lies in, as the plugins' transport reports
    /// it: its index (from 0), the tick it starts on and its time signature.
    pub fn bar_at(&self, tick: f64) -> (u64, u64, (u8, u8)) {
        let (bars, at) = (self.bars(), tick.max(0.0) as u64);
        let bar = bars.bar_of(at);
        (bar, bars.tick_of_bar(bar), bars.signature_at(at))
    }
}

/// The snapshot for `project` as `perf` plays it.
pub fn compile_playback(
    project: &Project,
    perf: &Performance,
    switch_at: Option<u64>,
) -> PlaybackSnapshot {
    let tree = project.track_tree();
    let muted: std::collections::BTreeSet<_> = tree
        .iter()
        .filter_map(|(&id, row)| (!row.audible).then_some(id))
        .collect();
    let part = |track: TrackId, id, launch, take| {
        let (owner, clip) = project.clip(id)?;
        if owner.id != track || muted.contains(&track) {
            return None;
        }
        let (notes, midi, audio) = match take {
            Some(id) => {
                let t = clip.comp.as_ref()?.take(id)?;
                let audio = if let Some(source) = &t.audio {
                    let mut solo = clip.as_ref().clone();
                    solo.audio = Some(Arc::new(crate::model::AudioClip::new(source.clone())));
                    audio::Source::for_clip(owner, &solo)
                } else {
                    None
                };
                (&t.notes, &t.midi, audio)
            }
            None => (
                &clip.notes,
                &clip.midi,
                audio::Source::for_clip(owner, clip),
            ),
        };
        Some(TrackPlay {
            track,
            clip: id,
            len: clip.len.max(1),
            launch,
            duration: None,
            audio,
            offset: 0,
            notes: notes.clone(),
            automation: if owner.frozen.is_some() {
                Arc::default()
            } else {
                Arc::new(clip.automation.clone())
            },
            midi: Arc::new(crate::model::MidiEvent::lanes(midi)),
        })
    };
    let tracks = match perf.audition {
        Some(a) => part(a.track, a.clip, a.launch, Some(a.take))
            .into_iter()
            .collect(),
        None => perf
            .active
            .iter()
            .filter(|(id, _)| {
                perf.song
                    .as_ref()
                    .is_none_or(|s| !s.timeline || s.overrides.contains(id))
            })
            .filter_map(|(&track, active)| part(track, active.clip, active.launch, None))
            .collect(),
    };
    PlaybackSnapshot {
        audition: perf.audition,
        epoch: 0,
        rev: project.rev,
        tempo: project.tempo,
        tracks,
        modulators: project
            .modulators
            .iter()
            .filter(|m| {
                m.modulator.check(m.target).is_ok()
                    && !muted.contains(&m.track)
                    && project.track(m.track).is_some_and(|t| t.frozen.is_none())
            })
            .cloned()
            .collect(),
        song: perf
            .song
            .as_ref()
            .filter(|_| perf.audition.is_none())
            .and_then(|s| super::song::SongPlay::compile(project, s, &tree))
            .map(|mut song| {
                if let Some(pass) = &perf.writing {
                    for (id, lines) in &mut song.automation {
                        for line in lines {
                            if let Some(overlay) = pass.preview(*id, line.target, u64::MAX) {
                                *line = overlay;
                            }
                        }
                    }
                }
                Arc::new(song)
            }),
        muted,
        switch_at,
        tempo_changes: match perf.song {
            Some(_) => Arc::new(project.tempo_changes.clone()),
            None => Arc::default(),
        },
        meter_changes: match perf.song {
            Some(_) => Arc::new(project.meter_changes.clone()),
            None => Arc::default(),
        },
    }
}

/// A channel message played alongside notes. Only the five expressive message
/// kinds enter through `EventKind::from_midi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expression {
    message: Msg,
    /// Only the first centre after a delivered bend needs the release reserve.
    wheel_release: bool,
    /// Arrival order within one same-frame controller group.
    order: usize,
}

impl Expression {
    pub fn message(self) -> Msg {
        self.message
    }

    /// Keep pedal-up, reset and channel-mode releases even under controller load.
    pub(crate) fn is_release(self) -> bool {
        self.wheel_release
            || matches!(self.message.pedal(), Some((_, _, 0..=63)))
            || matches!(
                self.message,
                Msg::Control {
                    controller: 120 | 121 | 123..=127,
                    ..
                }
            )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EventKind {
    Expression(Expression),
    NoteOn {
        pitch: u8,
        vel: u8,
    },
    NoteOff {
        pitch: u8,
    },
    /// A transport-synced parameter. None restores the underlying knob value.
    ModParam {
        insert: Option<InsertId>,
        id: u32,
        value: Option<f64>,
    },
    /// A rendered MIDI controller; None forgets its last transmitted value.
    ModCc {
        controller: u8,
        value: Option<u8>,
    },
    /// An automated parameter of the track's instrument (`insert` none) or
    /// of one of its inserts, in plugin units.
    Param {
        insert: Option<InsertId>,
        id: u32,
        value: f64,
    },
}

impl EventKind {
    fn ends_all_notes(self) -> bool {
        matches!(self, Self::Expression(e) if matches!(e.message,
            Msg::Control { controller: 120 | 123..=127, .. }))
    }

    pub(crate) fn is_release(self) -> bool {
        matches!(self, Self::NoteOff { .. })
            || matches!(self, Self::Expression(e) if e.is_release())
    }

    /// Channel messages a track can play. The transport follows its own MIDI route.
    pub fn from_midi(message: Msg) -> Option<Self> {
        Self::from_live_midi(message, false)
    }

    pub(crate) fn from_live_midi(message: Msg, bent: bool) -> Option<Self> {
        match message {
            Msg::NoteOn { key, velocity, .. } => Some(Self::NoteOn {
                pitch: key,
                vel: velocity,
            }),
            Msg::NoteOff { key, .. } => Some(Self::NoteOff { pitch: key }),
            Msg::Control { .. }
            | Msg::PitchBend { .. }
            | Msg::ChannelPressure { .. }
            | Msg::PolyPressure { .. }
            | Msg::Program { .. } => Some(Self::Expression(Expression {
                message,
                wheel_release: bent && matches!(message, Msg::PitchBend { value: 0, .. }),
                order: 0,
            })),
            Msg::Clock | Msg::Start | Msg::Continue | Msg::Stop | Msg::SongPosition { .. } => None,
        }
    }
}

/// A track event at a sample offset within the block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutEvent {
    pub frame: u32,
    pub track: TrackId,
    pub kind: EventKind,
}

/// Project owning an event when a block spans a snapshot handover.
pub(crate) fn epoch_at(frame: u32, before: u64, change: Option<(u32, u64)>) -> u64 {
    change
        .filter(|(at, _)| frame >= *at)
        .map_or(before, |(_, after)| after)
}

/// A sequenced attack waiting for earlier repeats on this track to be found.
#[derive(Clone, Copy)]
struct Attack {
    frame: u32,
    tick: f64,
    pitch: u8,
    vel: u8,
    end: f64,
}

/// A fixed-capacity event list: pushing never allocates; when full, events
/// are counted as dropped.
pub struct Events {
    list: Vec<Queued>,
    output: Vec<OutEvent>,
    live_attacks: Vec<Queued>,
    // Key and pedal releases from a route whose snapshot has already left.
    late_live_releases: Vec<(u64, OutEvent)>,
    // Outgoing notes belong to the old plugin plan, even when both projects
    // use the same track and pitch. MIDI sends these before new attacks.
    retired: Vec<(u64, OutEvent)>,
    // A mix plan can briefly outlive its snapshot. The plugin buffer still
    // has its original limit, so finish that plan's cleanup as slots free up.
    plan_epoch: Option<u64>,
    plan_offs: Vec<OutEvent>,
    // Live keys already sent to MIDI while their instrument plan is still loading.
    waiting_epoch: u64,
    waiting_keys: Vec<(TrackId, u8, u8)>,
    controls: Vec<Queued>,
    attacks: Vec<Attack>,
    pub dropped: u32,
}

impl Events {
    pub fn with_capacity(capacity: usize) -> Events {
        Events {
            list: Vec::with_capacity(capacity),
            output: Vec::with_capacity(capacity),
            live_attacks: Vec::with_capacity(capacity),
            late_live_releases: Vec::with_capacity(capacity),
            // The current snapshot and one mid-block switch can each retire a project.
            retired: Vec::with_capacity(2 * MAX_RELEASES),
            plan_epoch: None,
            plan_offs: Vec::with_capacity(MAX_RELEASES),
            waiting_epoch: 0,
            waiting_keys: Vec::with_capacity(capacity),
            controls: Vec::with_capacity(capacity),
            attacks: Vec::with_capacity(capacity),
            dropped: 0,
        }
    }

    fn push(&mut self, event: impl Into<Queued>) -> bool {
        if self.list.len() < self.list.capacity() {
            self.list.push(event.into());
            true
        } else {
            self.dropped += 1;
            false
        }
    }

    fn retire(&mut self, epoch: u64, release: OutEvent) {
        if self.retired.len() < self.retired.capacity() {
            self.retired.push((epoch, release));
        } else {
            self.dropped += 1;
        }
    }

    /// One attack per pitch and sample. For coincident attacks the latest
    /// start supplies the velocity and gate, with clip order breaking ties.
    fn queue_attack(&mut self, attack: Attack) {
        let key = (attack.frame, attack.pitch);
        match self
            .attacks
            .binary_search_by_key(&key, |a| (a.frame, a.pitch))
        {
            Ok(i) => {
                if self.attacks[i].tick <= attack.tick {
                    self.attacks[i] = attack;
                }
            }
            Err(i) if self.attacks.len() < self.attacks.capacity() => {
                self.attacks.insert(i, attack);
            }
            Err(_) => self.dropped += 1,
        }
    }

    /// Controls borrow only the slots left after all notes and releases.
    fn control(&mut self, event: impl Into<Queued>) {
        if self.controls.len() < self.controls.capacity() {
            self.controls.push(event.into());
        } else {
            self.dropped += 1;
        }
    }

    fn admit(&mut self, entry: impl Into<Queued>, defer: bool) {
        let mut entry = entry.into();
        if let EventKind::Expression(expression) = &mut entry.event.kind {
            expression.order = self.controls.len() + self.list.len();
            if defer || !expression.is_release() {
                self.control(entry);
                return;
            }
        }
        // Public callers may inspect an admitted event before sorting.
        if self.push(entry) {
            self.output.push(entry.event);
        }
    }

    pub fn add(&mut self, event: OutEvent) {
        self.admit(event, false);
    }

    pub(crate) fn set_mix_plan(&mut self, epoch: u64) {
        if self.plan_epoch != Some(epoch) {
            self.plan_offs.clear();
            self.plan_epoch = Some(epoch);
        }
    }

    fn update_waiting_key(&mut self, event: OutEvent, waiting: bool) {
        let (pitch, attack) = match event.kind {
            EventKind::NoteOn { pitch, vel } => (pitch, (waiting && vel != 0).then_some(vel)),
            EventKind::NoteOff { pitch } => (pitch, None),
            kind if kind.ends_all_notes() => {
                self.waiting_keys
                    .retain(|(track, _, _)| *track != event.track);
                return;
            }
            _ => return,
        };
        let existing = self
            .waiting_keys
            .iter()
            .position(|&(track, key, _)| track == event.track && key == pitch);
        match (existing, attack) {
            (Some(i), Some(vel)) => self.waiting_keys[i].2 = vel,
            (Some(i), None) => {
                self.waiting_keys.swap_remove(i);
            }
            (None, Some(vel)) if self.waiting_keys.len() < self.waiting_keys.capacity() => {
                self.waiting_keys.push((event.track, pitch, vel));
            }
            // The wire already heard this press. Without room to remember it,
            // the instrument cannot start it when the mix plan catches up.
            (None, Some(_)) => self.dropped += 1,
            (None, None) => {}
        }
    }

    fn add_live(
        &mut self,
        live: impl Iterator<Item = (u64, OutEvent)>,
        epoch: u64,
        pending_offs: &mut Vec<OutEvent>,
    ) {
        // A carried sequencer release must not consume a live key-up's slot.
        // Admit the live releases, the carried releases, then new live attacks.
        if self.waiting_epoch != epoch {
            self.waiting_keys.clear();
            self.waiting_epoch = epoch;
        }
        let waiting = self.plan_epoch.is_some_and(|plan| plan < epoch);
        let first_live = self.list.len();
        let mut saw_press_or_pedal = false;
        for (index, (owner, event)) in live.enumerate() {
            if owner != epoch {
                if owner < epoch && event.kind.is_release() {
                    if self.late_live_releases.len() < self.late_live_releases.capacity() {
                        self.late_live_releases
                            .push((owner, OutEvent { frame: 0, ..event }));
                    } else {
                        self.dropped += 1;
                    }
                }
                continue;
            }
            let press = matches!(event.kind, EventKind::NoteOn { vel: 1.., .. });
            if waiting || (!press && !self.waiting_keys.is_empty()) {
                self.update_waiting_key(event, waiting);
            }
            if press && !pending_offs.is_empty() {
                if self.live_attacks.len() < self.list.capacity() {
                    self.live_attacks.push(Queued::live(event, index));
                } else {
                    self.dropped += 1;
                }
            } else if let EventKind::Expression(expression) = event.kind {
                saw_press_or_pedal |= expression.message.pedal().is_some();
                let entry = Queued::live(event, index);
                if expression.is_release() {
                    self.push(entry);
                } else {
                    self.control(entry);
                }
            } else if press
                || (saw_press_or_pedal && matches!(event.kind, EventKind::NoteOff { .. }))
            {
                self.push(Queued::live(event, index));
            } else {
                self.add(event);
            }
            saw_press_or_pedal |= press;
        }
        while self.list.len() < self.list.capacity()
            && let Some(release) = pending_offs.pop()
        {
            self.push(release);
        }
        let take = self
            .live_attacks
            .len()
            .min(self.list.capacity() - self.list.len());
        self.list.extend_from_slice(&self.live_attacks[..take]);
        self.dropped += (self.live_attacks.len() - take) as u32;
        self.live_attacks.clear();

        // A release cancels a held key immediately. A repeated press on the
        // arriving plan replaces it only if the press survived admission.
        // Sequenced attacks have not yet been added to this block.
        if self.plan_epoch == Some(epoch) && !self.waiting_keys.is_empty() {
            for i in first_live..self.list.len() {
                let event = self.list[i].event;
                if matches!(event.kind, EventKind::NoteOn { vel: 1.., .. }) {
                    self.update_waiting_key(event, false);
                }
            }
        }
    }

    /// Prior notes normally end first. A live key-up follows a press of that
    /// key or a pedal change that came before it at the same frame.
    pub fn sort(&mut self) {
        self.order();
        self.publish();
    }

    fn order(&mut self) -> usize {
        // A burst of controller values cannot take the slots a later piece of
        // this block needs for its notes or for restoring a plugin parameter.
        let take = self
            .controls
            .len()
            .min(self.list.capacity() - self.list.len());
        self.list.extend_from_slice(&self.controls[..take]);
        self.dropped += (self.controls.len() - take) as u32;
        self.controls.clear();
        Queued::sort(&mut self.list);
        take
    }

    fn publish(&mut self) {
        self.output.clear();
        self.output
            .extend(self.list.iter().map(|entry| entry.event));
    }

    pub fn as_slice(&self) -> &[OutEvent] {
        &self.output
    }

    fn make_room_for_releases(&mut self, releases: usize) {
        let shortage = releases.saturating_sub(self.list.capacity() - self.list.len());
        if shortage == 0 {
            return;
        }
        let parameter = |entry: &Queued| {
            matches!(
                entry.event.kind,
                EventKind::Param { .. } | EventKind::ModParam { .. } | EventKind::ModCc { .. }
            )
        };
        // Keep the earliest parameter events that fit around notes and releases.
        let mut keep = self
            .list
            .iter()
            .filter(|e| parameter(e))
            .count()
            .saturating_sub(shortage);
        let before = self.list.len();
        self.list.retain(|event| {
            if !parameter(event) {
                return true;
            }
            if keep == 0 {
                return false;
            }
            keep -= 1;
            true
        });
        self.dropped += (before - self.list.len()) as u32;
    }

    /// Only count releases when the whole block might not fit on the MIDI wire.
    pub(crate) fn midi_release_reserve(&self, slots: usize) -> usize {
        let retiring = self.late_live_releases.len() + self.retired.len();
        if slots >= retiring + self.output.len() {
            return 0;
        }
        retiring + self.output.iter().filter(|e| e.kind.is_release()).count()
    }

    /// Deliver the departing project's releases before a replacement can play
    /// the same key on the same physical port.
    pub(crate) fn midi_events(
        &self,
        epoch: u64,
        change: Option<(u32, u64)>,
    ) -> impl Iterator<Item = (u64, OutEvent)> + '_ {
        let mut playing = self.output.iter().copied().peekable();
        let mut retired = self.retired.iter().copied().peekable();
        let sequenced = std::iter::from_fn(move || {
            if let Some((_, release)) = retired.peek()
                && playing.peek().is_none_or(|e| release.frame <= e.frame)
            {
                return retired.next();
            }
            playing
                .next()
                .map(|e| (epoch_at(e.frame, epoch, change), e))
        });
        self.late_live_releases.iter().copied().chain(sequenced)
    }

    /// MIDI has consumed its stream. Admit attacks and live expression for
    /// this plan. Keep ordinary live key-ups and the plan's sequencer releases.
    pub(crate) fn for_mix_plan(
        &mut self,
        plan: u64,
        epoch: u64,
        change: Option<(u32, u64)>,
    ) -> &[OutEvent] {
        let handover = change.is_some_and(|(_, next)| next != epoch);
        if plan != epoch || handover {
            self.list.retain(|entry| match entry.event.kind {
                EventKind::Expression(_) | EventKind::NoteOn { .. } | EventKind::NoteOff { .. } => {
                    epoch_at(entry.event.frame, epoch, change) == plan
                }
                _ => true,
            });
        }
        self.set_mix_plan(plan);
        self.late_live_releases.retain(|(owner, _)| *owner == plan);
        self.retired.retain(|(owner, _)| *owner == plan);
        let late = self.late_live_releases.len();
        self.make_room_for_releases(late + self.plan_offs.len() + self.retired.len());
        // A late release's plan predates the active snapshot, so only parameter
        // events from that snapshot can have survived the epoch filter above.
        let room = self.list.capacity() - self.list.len();
        self.dropped += late.saturating_sub(room) as u32;
        self.list.extend(
            self.late_live_releases
                .drain(..)
                .take(room)
                .map(|(_, e)| Queued::from(e)),
        );
        let count = self.list.len();
        let take = self.plan_offs.len().min(self.list.capacity() - count);
        self.list
            .extend(self.plan_offs.drain(..take).map(Queued::from));
        for (_, release) in self.retired.drain(..) {
            if self.list.len() < self.list.capacity() {
                self.list.push(release.into());
            } else if self.plan_offs.len() < self.plan_offs.capacity() {
                self.plan_offs.push(OutEvent {
                    frame: 0,
                    ..release
                });
            } else {
                self.dropped += 1;
            }
        }
        // A release or retrigger on this block has already removed its pending
        // key. Play the others once, after allocating space for all releases.
        if self.waiting_epoch == plan {
            let take = self
                .waiting_keys
                .len()
                .min(self.list.capacity() - self.list.len());
            self.list.extend(
                self.waiting_keys
                    .drain(..take)
                    .map(|(track, pitch, vel)| OutEvent {
                        frame: 0,
                        track,
                        kind: EventKind::NoteOn { pitch, vel },
                    })
                    .map(Queued::from),
            );
        }
        if late > 0 || self.list.len() != count {
            Queued::sort(&mut self.list);
            self.publish();
        } else if self.output.len() != count {
            // Filtering an outgoing epoch removed entries without adding any.
            self.publish();
        }
        self.as_slice()
    }

    pub fn clear(&mut self) {
        self.list.clear();
        self.output.clear();
        self.retired.clear();
        self.late_live_releases.clear();
        self.controls.clear();
        self.dropped = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Sounding {
    track: TrackId,
    clip: ClipId,
    launch: u64,
    pitch: u8,
    /// Song tick of its note-off.
    end: f64,
}

impl Sounding {
    fn release(self, frame: u32) -> OutEvent {
        OutEvent {
            frame,
            track: self.track,
            kind: EventKind::NoteOff { pitch: self.pitch },
        }
    }
}

/// What the renderer carries from block to block.
///
/// The song position is not summed block by block, which would drift: it is
/// the tick of an anchor plus the ticks whole samples since then pass at the
/// anchor's pace (in closed form through a ramp), re-anchored where the
/// tempo changes its course (on the exact, fractional sample it does), and
/// on each block that starts inside a ramp.
pub struct RenderState {
    audition: Option<crate::model::Audition>,
    pub(crate) recheck_mutes: bool,
    release_modulators: bool,
    release_on_seek: bool,
    chase_midi: bool,
    midi: midi::State,
    pub playing: bool,
    /// Samples rendered since playback started.
    sample: u64,
    /// The sample (fractional) the anchor's tick sounds on.
    anchor_at: f64,
    anchor_tick: f64,
    /// How fast ticks pass from the anchor on.
    pace: Pace,
    /// Where the last block's song took each course, in samples: its start
    /// and each change of tempo after it.
    turns: Vec<Knot>,
    /// Where the song ends, if anywhere but its own end.
    end: Option<f64>,
    epoch: u64,
    sounding: Vec<Sounding>,
    /// Releases the previous block could not emit, including on Stop.
    pending_offs: Vec<OutEvent>,
    gates: modulation::Gates,
    idle_tick: f64,
}

impl Default for RenderState {
    fn default() -> Self {
        RenderState {
            audition: None,
            recheck_mutes: false,
            release_modulators: false,
            release_on_seek: false,
            chase_midi: false,
            midi: midi::State::default(),
            playing: false,
            sample: 0,
            anchor_at: 0.0,
            anchor_tick: 0.0,
            pace: Pace::default(),
            turns: Vec::with_capacity(KNOTS - 1),
            end: None,
            epoch: 0,
            sounding: Vec::with_capacity(MAX_SOUNDING),
            pending_offs: Vec::with_capacity(MAX_SOUNDING),
            gates: modulation::Gates::default(),
            idle_tick: 0.0,
        }
    }
}

impl RenderState {
    pub(crate) fn epoch_at_block_start(
        &self,
        cur: &PlaybackSnapshot,
        next: Option<&PlaybackSnapshot>,
    ) -> u64 {
        next.filter(|n| !self.playing || n.switch_at.is_none_or(|t| t as f64 <= self.tick()))
            .unwrap_or(cur)
            .epoch
    }

    fn enter_project(&mut self, epoch: u64, frame: u32, out: &mut Events) {
        if self.epoch == epoch {
            return;
        }
        let previous = std::mem::replace(&mut self.epoch, epoch);
        self.midi.new_project(previous, frame, out);
        self.chase_midi = true;
        let releases = self
            .pending_offs
            .drain(..)
            .chain(self.sounding.drain(..).map(|note| note.release(0)));
        for event in releases {
            out.retire(previous, OutEvent { frame, ..event });
        }
    }

    /// Start playing from song tick `tick`.
    pub fn play_from(&mut self, tick: f64) {
        self.midi.locate();
        self.release_modulators |= self.playing;
        self.gates.clear();
        self.release_on_seek = !self.sounding.is_empty();
        self.chase_midi = true;
        self.playing = true;
        self.sample = 0;
        self.anchor_at = 0.0;
        self.anchor_tick = tick;
    }

    pub fn stop(&mut self) {
        self.release_modulators |= self.playing || self.gates.active();
        self.gates.clear();
        self.playing = false;
    }

    /// End the song at `tick`: nothing starts from there on, every
    /// sounding note stops on its frame and the song stops.
    pub fn end_at(&mut self, tick: Option<f64>) {
        self.end = tick;
    }

    /// The song position, in ticks, at the end of the last block.
    pub fn tick(&self) -> f64 {
        self.tick_at(self.sample)
    }

    /// Samples rendered since playback started.
    pub fn sample(&self) -> u64 {
        self.sample
    }

    fn tick_at(&self, sample: u64) -> f64 {
        self.anchor_tick + self.pace.ticks(sample as f64 - self.anchor_at)
    }

    /// The pace at song tick `tick`, on the anchor's course.
    fn pace_at(&self, tick: f64) -> Pace {
        self.pace.after(tick - self.anchor_tick)
    }

    /// Move the anchor to (fractional) sample `at` at `tick`, with `pace`
    /// from there on.
    fn anchor(&mut self, at: f64, tick: f64, pace: Pace) {
        self.anchor_at = at;
        self.anchor_tick = tick;
        self.pace = pace;
    }

    /// Where the last block's song took each course: frames into the block
    /// (fractional), the tick there and ticks a sample from there; the
    /// block's start first.
    pub fn turns(&self) -> &[Knot] {
        &self.turns
    }

    fn turn(&mut self, frame: f64, tick: f64, pace: Pace) {
        if self.turns.len() < self.turns.capacity() {
            self.turns.push(Knot {
                secs: frame,
                tick,
                pace,
            });
        }
    }

    /// Notes sounding now.
    pub fn sounding(&self) -> usize {
        self.sounding.len() + self.pending_offs.len()
    }
}

/// Ticks per sample at `bpm`.
pub fn ticks_per_sample(bpm: f64, sample_rate: f64) -> f64 {
    bpm * f64::from(PPQ) / (60.0 * sample_rate)
}

/// Where a clip-local tick lands with swing: each pair of sixteenths keeps
/// its length, the first grows by `swing / 2` and the second shrinks by as
/// much (0.5 puts the off-beat at 62.5 % of the pair, 1.0 at 75 %).
pub fn swing_tick(tick: f64, swing: f32) -> f64 {
    let s = f64::from(SIXTEENTH);
    let pair = 2.0 * s;
    let base = (tick / pair).floor() * pair;
    let x = tick - base;
    let k = f64::from(swing.clamp(0.0, 1.0)) * 0.5;
    let warped = if x < s {
        x * (1.0 + k)
    } else {
        s * (1.0 + k) + (x - s) * (1.0 - k)
    };
    base + warped
}

/// Tolerance, in samples, for turning tick positions into frames: tempo
/// ratios are rarely exact in binary (120 BPM at 48 kHz is 0.04 ticks per
/// sample), and a note on a sample boundary must not slip to the one before.
pub(crate) const FRAME_EPSILON: f64 = 1e-6;

/// The span of song ticks `[from, to)`, block frames `[frame, end)`; `from`
/// sounds on (fractional) frame `origin`, inside `frame`.
struct Span {
    from: f64,
    to: f64,
    frame: u32,
    origin: f64,
    end: u32,
    /// How fast ticks pass from `from` on.
    pace: Pace,
}

impl Span {
    /// The (fractional) frame song tick `tick` sounds on.
    fn at(&self, tick: f64) -> f64 {
        self.origin + self.pace.time(tick - self.from)
    }

    fn tick_of(&self, frame: u32) -> f64 {
        self.from + self.pace.ticks(f64::from(frame) - self.origin)
    }

    /// The first frame at or after a control breakpoint, possibly in the next piece.
    fn control_frame(&self, tick: f64) -> u32 {
        ((self.at(tick) - FRAME_EPSILON).ceil() as u32).max(self.frame)
    }

    /// The block frame of song tick `tick` (which lies in the span).
    fn frame_of(&self, tick: f64) -> u32 {
        let frame = (self.at(tick.max(self.from)) + FRAME_EPSILON) as u32;
        frame
            .max(self.frame)
            .min(self.end.saturating_sub(1).max(self.frame))
    }
}

fn note_off(state: &mut RenderState, at: usize, frame: u32, out: &mut Events) {
    let s = state.sounding.swap_remove(at);
    let release = s.release(frame);
    // push already counted the missed slot. Never grow the backlog on the audio thread.
    if !out.push(release) && state.pending_offs.len() < state.pending_offs.capacity() {
        state.pending_offs.push(OutEvent {
            frame: 0,
            ..release
        });
    }
}

fn release_changed(
    snap: &PlaybackSnapshot,
    state: &mut RenderState,
    tick: u64,
    frame: u32,
    out: &mut Events,
) {
    let timeline = snap.song.as_ref().filter(|s| s.timeline);
    if snap.muted.is_empty() && timeline.is_none() {
        return;
    }
    for i in (0..state.sounding.len()).rev() {
        let held = state.sounding[i];
        let replaced = timeline.is_some_and(|s| {
            let active = s.playing(held.track, tick).or_else(|| {
                snap.tracks
                    .iter()
                    .find(|t| t.track == held.track)
                    .map(|t| (t, t.launch))
            });
            active.is_none_or(|(t, launch)| t.clip != held.clip || launch != held.launch)
        });
        if replaced || snap.muted.contains(&held.track) {
            note_off(state, i, frame, out);
        }
    }
}

/// Start a note at song tick `tick` of `span`, ending an earlier one of the
/// same pitch on the track first: at its own end when that comes before
/// (a short ratchet's repeats can share one block), else on this frame.
fn note_on(
    state: &mut RenderState,
    sounding: Sounding,
    vel: u8,
    (span, tick): (&Span, f64),
    out: &mut Events,
) {
    let frame = span.frame_of(tick);
    if let Some(at) = state
        .sounding
        .iter()
        .position(|s| s.track == sounding.track && s.pitch == sounding.pitch)
    {
        let end = state.sounding[at].end.min(tick);
        note_off(state, at, span.frame_of(end), out);
    }
    if state.sounding.len() == MAX_SOUNDING {
        out.dropped += 1;
        return;
    }
    if out.push(OutEvent {
        frame,
        track: sounding.track,
        kind: EventKind::NoteOn {
            pitch: sounding.pitch,
            vel,
        },
    }) {
        state.sounding.push(sounding);
    }
}

/// Render a placement or launch, including its device automation.
fn play_clip(
    snap: &PlaybackSnapshot,
    track: &TrackPlay,
    launch_tick: u64,
    span: &Span,
    state: &mut RenderState,
    out: &mut Events,
    audio: &mut dyn FnMut(audio::Piece<'_>),
) {
    automate(track, launch_tick, span, out);
    let (len, launch) = (f64::from(track.len), launch_tick as f64);
    // Where the clip's first pass began; nothing sounds before the launch.
    let origin = launch - f64::from(track.offset);
    let from = span.from.max(launch);
    if from >= span.to {
        return;
    }
    // A clip launch cuts the old clip's held notes on this track only.
    if launch >= span.from {
        for i in (0..state.sounding.len()).rev() {
            if state.sounding[i].track == track.track {
                note_off(state, i, span.frame_of(launch), out);
            }
        }
    }
    if let Some(source) = &track.audio {
        audio(audio::Piece {
            snap,
            track,
            source,
            launch: launch_tick,
            span,
        });
        return;
    }
    let first = ((from - origin) / len).floor() as u64;
    let last = ((span.to - origin) / len).ceil() as u64;
    for pass in first..last {
        let pass_start = origin + pass as f64 * len;
        // Clip-local window of this pass inside the span.
        let lo = from.max(pass_start) - pass_start;
        let hi = span.to.min(pass_start + len) - pass_start;
        if lo >= hi {
            continue;
        }
        let chase = pass == first && (state.chase_midi || launch >= span.from);
        state.midi.render(
            (track, launch_tick, pass),
            pass_start,
            lo..hi,
            chase,
            span,
            out,
        );
        for note in track.notes.iter() {
            if !note.cond.plays(pass)
                || !prob_hit(note.prob, note.id as usize, pass as u32, track.track.0)
            {
                continue;
            }
            let start = swing_tick(f64::from(note.start), snap.tempo.swing);
            let slot = f64::from(note.len) / f64::from(note.ratchet.max(1));
            // A ratchet's repeats each sound for half their slot.
            let sound = if note.ratchet > 1 { slot * 0.5 } else { slot };
            for r in 0..note.ratchet.max(1) {
                let on = start + f64::from(r) * slot;
                if on < lo || on >= hi {
                    continue;
                }
                let tick = pass_start + on;
                out.queue_attack(Attack {
                    frame: span.frame_of(tick),
                    tick,
                    pitch: note.pitch,
                    vel: note.vel,
                    end: (tick + sound.max(1.0)).min(
                        track
                            .duration
                            .map_or(f64::INFINITY, |d| launch + f64::from(d)),
                    ),
                });
            }
        }
    }
    // A repeat of the first note in the clip can follow a later note's
    // attack in this block. Only now is the order of retriggers known.
    for i in 0..out.attacks.len() {
        let attack = out.attacks[i];
        let sounding = Sounding {
            track: track.track,
            clip: track.clip,
            launch: launch as u64,
            pitch: attack.pitch,
            end: attack.end,
        };
        note_on(state, sounding, attack.vel, (span, attack.tick), out);
    }
    out.attacks.clear();
}

/// End every sounding note whose note-off falls before the span's end.
fn end_notes(span: &Span, state: &mut RenderState, out: &mut Events) {
    let mut at = 0;
    while at < state.sounding.len() {
        let end = state.sounding[at].end;
        if end < span.to {
            note_off(state, at, span.frame_of(end), out);
        } else {
            at += 1;
        }
    }
}

/// Emit the automation of `track`, launched at `launch`, in the span: each
/// parameter's value where the span starts and at each of its points inside
/// the span, one value per frame (the latest), as the sort that follows
/// does not keep their order.
fn automate(track: &TrackPlay, launch: u64, span: &Span, out: &mut Events) {
    let (len, launch) = (f64::from(track.len), launch as f64);
    let origin = launch - f64::from(track.offset);
    let from = span.from.max(launch);
    if track.automation.is_empty() || from >= span.to {
        return;
    }
    let first = ((from - origin) / len).floor() as u64;
    let last = ((span.to - origin) / len).ceil() as u64;
    for lane in track.automation.iter() {
        let at = |(frame, value)| OutEvent {
            frame,
            track: track.track,
            kind: EventKind::Param {
                insert: lane.target.insert,
                id: lane.target.id,
                value,
            },
        };
        let local = (from - origin).rem_euclid(len);
        let start = lane.value_at(local).map(|v| (span.frame_of(from), v));
        let points = (first..last).flat_map(|pass| {
            let pass_start = origin + pass as f64 * len;
            lane.points
                .iter()
                .map(move |p| (pass_start + f64::from(p.tick), p.value))
        });
        let inside = points
            .filter(|&(tick, _)| tick > from && tick < span.to)
            .map(|(tick, value)| (span.frame_of(tick), value));
        parameters(out, at, start.into_iter().chain(inside));
    }
}

/// Keep only the last breakpoint on a sample, including the first frame.
fn parameters(
    out: &mut Events,
    at: impl Fn((u32, f64)) -> OutEvent,
    values: impl Iterator<Item = (u32, f64)>,
) {
    let mut pending: Option<(u32, f64)> = None;
    for (frame, value) in values {
        match &mut pending {
            Some((f, v)) if *f == frame => *v = value,
            _ => {
                if let Some(done) = pending.replace((frame, value)) {
                    out.push(at(done));
                }
            }
        }
    }
    if let Some(done) = pending {
        out.push(at(done));
    }
}

/// A song piece never crosses a loop seam. Chase at its start and also
/// deliver the exact breakpoints, even on tracks with no clip here.
fn timeline_parameters(song: &super::song::SongPlay, span: &Span, out: &mut Events) {
    use crate::model::LaneTarget;

    if song.automation.is_empty() {
        return;
    }
    let Some((from, _)) = song.place(span.from) else {
        return;
    };
    let base = span.from - from;
    for (&track, lines) in &song.automation {
        for line in lines {
            let LaneTarget::Parameter { insert, id } = line.target else {
                continue;
            };
            let at = |(frame, value)| OutEvent {
                frame,
                track,
                kind: EventKind::Param { insert, id, value },
            };
            let start = line.value_at(from).map(|v| (span.frame, v));
            let i = line.points.partition_point(|p| f64::from(p.tick) <= from);
            let inside = line.points[i..]
                .iter()
                .take_while(|p| base + f64::from(p.tick) < span.to)
                .map(|p| (span.frame_of(base + f64::from(p.tick)), p.value));
            parameters(out, at, start.into_iter().chain(inside));
        }
    }
}

fn render_span(
    snap: &PlaybackSnapshot,
    span: &Span,
    state: &mut RenderState,
    out: &mut Events,
    first: &mut usize,
    audio: &mut dyn FnMut(audio::Piece<'_>),
) -> Option<(u32, u64)> {
    if span.from >= span.to {
        return None;
    }
    // A bar preview can also replace the current snapshot directly. Compare
    // with what sounded, since different takes can share a clip and launch.
    if state.audition != snap.audition {
        state.midi.wheels.cut(span.frame);
        state.audition = snap.audition;
        for i in (0..state.sounding.len()).rev() {
            note_off(state, i, span.frame, out);
        }
        state.midi.pedals.stop(span.frame, out);
        state.chase_midi = true;
    }
    let Some(song) = &snap.song else {
        state
            .midi
            .pedals
            .changed(snap, span.from as u64, span.frame, out);
        for track in &snap.tracks {
            play_clip(snap, track, track.launch, span, state, out, audio);
        }
        state.chase_midi = false;
        end_notes(span, state, out);
        state.gates.render(snap, span, first, out, true);
        return None;
    };
    let mut from = span.from;
    while from < span.to {
        let tick = from.floor().max(0.0) as u64;
        if !song.timeline && !song.looped && tick >= song.start + song.length {
            return Some((span.frame_of(from), song.start + song.length));
        }
        let to = song
            .next_boundary(tick)
            .map_or(span.to, |b| span.to.min(b as f64));
        let frame = span.frame_of(from);
        state.midi.pedals.changed(snap, tick, frame, out);
        let wrapped = song.timeline && song.wraps_at(tick) && from == tick as f64;
        if wrapped {
            for i in (0..state.sounding.len()).rev() {
                if song.lanes.contains_key(&state.sounding[i].track) {
                    note_off(state, i, frame, out);
                }
            }
        }
        let end = if to == span.to {
            span.end
        } else {
            span.frame_of(to).max(frame + 1)
        };
        let piece = Span {
            from,
            to,
            frame,
            origin: span.at(from),
            end,
            pace: span.pace.after(from - span.from),
        };
        timeline_parameters(song, &piece, out);
        for t in &snap.tracks {
            if song.playing(t.track, tick).is_none() {
                play_clip(snap, t, t.launch, &piece, state, out, audio);
            }
        }
        state.chase_midi |= wrapped;
        for &track in song.lanes.keys() {
            if let Some((t, launch)) = song.playing(track, tick) {
                play_clip(snap, t, launch, &piece, state, out, audio);
            }
        }
        state.chase_midi = false;
        end_notes(&piece, state, out);
        state.gates.render(snap, &piece, first, out, true);
        from = to;
    }
    None
}

/// Render one block of `frames` samples.  `next`, if given, takes over at its
/// `switch_at` tick (or at once) and from that frame on its tempo and notes
/// apply; the frame is returned.  Events come out sorted by frame, note-offs
/// before note-ons at the same frame.  While stopped, every sounding note
/// ends at frame 0 and any `next` takes over at once.
pub fn render_block(
    cur: &PlaybackSnapshot,
    next: Option<&PlaybackSnapshot>,
    state: &mut RenderState,
    frames: u32,
    sample_rate: f64,
    out: &mut Events,
) -> Option<u32> {
    render_with_live(
        cur,
        next,
        state,
        frames,
        sample_rate,
        out,
        std::iter::empty(),
    )
}

/// Routed live events enter the same render span as sequenced notes, including
/// while the transport is stopped. They are never added to a clip here.
pub fn render_with_live(
    cur: &PlaybackSnapshot,
    next: Option<&PlaybackSnapshot>,
    state: &mut RenderState,
    frames: u32,
    sample_rate: f64,
    out: &mut Events,
    live: impl Iterator<Item = (u64, OutEvent)>,
) -> Option<u32> {
    render_into(
        (cur, next),
        state,
        frames,
        sample_rate,
        out,
        live,
        &mut |_| {},
    )
}

/// The engine also consumes audio from the same spans as its MIDI events.
pub(crate) fn render_into(
    (cur, next): (&PlaybackSnapshot, Option<&PlaybackSnapshot>),
    state: &mut RenderState,
    frames: u32,
    sample_rate: f64,
    out: &mut Events,
    live: impl Iterator<Item = (u64, OutEvent)>,
    audio: &mut dyn FnMut(audio::Piece<'_>),
) -> Option<u32> {
    out.clear();
    state.turns.clear();
    let epoch = state.epoch_at_block_start(cur, next);
    state.enter_project(epoch, 0, out);
    if !state.playing || std::mem::take(&mut state.release_on_seek) {
        for note in state.sounding.drain(..) {
            if state.pending_offs.len() < state.pending_offs.capacity() {
                state.pending_offs.push(note.release(0));
            } else {
                out.dropped += 1;
            }
        }
    }
    out.add_live(live, epoch, &mut state.pending_offs);
    state.midi.pedals.begin(state.playing, out);
    let mut first = 0;
    if std::mem::take(&mut state.release_modulators) {
        modulation::release(cur, None, 0, out);
    }
    if std::mem::take(&mut state.recheck_mutes) {
        release_changed(cur, state, state.tick().max(0.0) as u64, 0, out);
    }
    if !state.playing {
        if state.audition.take().is_some() {
            state.midi.wheels.cut(0);
        }
        let snap = next.unwrap_or(cur);
        if next.is_some() {
            modulation::release(cur, next, 0, out);
        }
        let pace = Pace::new(snap.tempo.bpm, 0.0, sample_rate);
        let span = Span {
            from: state.idle_tick,
            to: state.idle_tick + pace.ticks(f64::from(frames)),
            frame: 0,
            origin: 0.0,
            end: frames,
            pace,
        };
        state.gates.render(snap, &span, &mut first, out, false);
        state.idle_tick = span.to;
        state.midi.finish(out);
        return next.map(|_| 0);
    }
    let pace = pace_at(cur, state.tick(), sample_rate);
    if state.pace != pace {
        // First block, the tempo of `cur` differs from the anchor's, or a
        // ramp goes on: from here in closed form, as the anchor's would.
        let now = state.tick_at(state.sample);
        state.anchor(state.sample as f64, now, pace);
    }
    let block_start = state.sample;
    let block_end = block_start + u64::from(frames);
    let mut snap = cur;
    let mut switched = None;
    // Where the next span starts: its frame, the tick there and the
    // (fractional) frame that tick sounds on, past a tempo change.
    let (mut frame, mut from, mut origin) = (0, state.tick_at(block_start), 0.0);
    state.turn(0.0, from, state.pace_at(from));
    while frame < frames {
        let end = state.tick_at(block_end);
        let pace = state.pace_at(from);
        // The first frame at or after song tick `at`.
        let line = |at: f64| {
            let at = (origin + pace.time(at - from) - FRAME_EPSILON).ceil();
            (at.max(f64::from(frame)) as u32).min(frames)
        };
        // Does `next` take over inside the rest of the block?
        let switch = match (switched, next) {
            (None, Some(n)) => {
                let at = n.switch_at.map_or(from, |t| t as f64).max(from);
                (at < end).then_some((n, at))
            }
            _ => None,
        };
        let (mut to, mut to_frame) = match switch {
            Some((_, at)) => (at, line(at)),
            None => (end, frames),
        };
        let mut switch = switch;
        // The song changes tempo first: up to there, then on at the new one.
        let mut change = None;
        if let Some(at) = next_tempo_change(snap, from).filter(|&at| at < to) {
            (to, to_frame) = (at, line(at));
            change = Some(at);
            switch = None;
        }
        // The song ends first: up to there, then everything stops.
        let mut ending = false;
        if let Some(at) = state.end.filter(|&at| at < to) {
            (to, to_frame) = (at.max(from), line(at));
            switch = None;
            change = None;
            ending = to_frame < frames;
        }
        let span = Span {
            from,
            to,
            frame,
            origin,
            end: to_frame.max(frame + 1).min(frames),
            pace,
        };
        let stop = render_span(snap, &span, state, out, &mut first, audio)
            .map(|(frame, tick)| (frame, tick as f64))
            .or(ending.then_some((to_frame, to)));
        if let Some((stop_frame, tick)) = stop {
            while !state.sounding.is_empty() {
                note_off(state, state.sounding.len() - 1, stop_frame, out);
            }
            state.midi.pedals.stop(stop_frame, out);
            state.sample = block_start + u64::from(stop_frame);
            state.anchor(state.sample as f64, tick, state.pace_at(tick));
            state.stop();
            state.release_modulators = false;
            modulation::release(snap, None, stop_frame, out);
            break;
        }
        frame = to_frame;
        if let Some((n, at)) = switch {
            if frame == frames {
                // The first sample of the new snapshot belongs to the next
                // block. Keep its exact tick so notes on the bar still start.
                state.anchor(block_end as f64, at, state.pace_at(at));
                break;
            }
            state.enter_project(n.epoch, frame, out);
            modulation::release(snap, Some(n), frame, out);
            snap = n;
            release_changed(n, state, at as u64, frame, out);
            switched = Some(frame);
            // The next snapshot takes over on its frame, at its tick.
            let pace = pace_at(n, at, sample_rate);
            state.anchor((block_start + u64::from(frame)) as f64, at, pace);
            state.turn(f64::from(frame), at, pace);
            (from, origin) = (at, f64::from(frame));
        } else if let Some(at) = change {
            // The tempo changes course on the exact sample it is reached;
            // what follows sounds from the frame that sample falls in, as
            // without the change, even the block's last.
            let exact = span.at(at);
            let pace = pace_at(snap, at, sample_rate);
            state.anchor(block_start as f64 + exact, at, pace);
            state.turn(exact, at, pace);
            (from, origin) = (at, exact);
            frame = ((exact + FRAME_EPSILON) as u32).min(frames - 1);
        }
    }
    if state.playing {
        state.sample = block_end;
    }
    state.midi.finish(out);
    switched
}
