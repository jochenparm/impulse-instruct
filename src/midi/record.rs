//! One clock and one undoable edit for all tracks of a recording pass.

mod audio;
mod timeline;
pub(crate) use audio::Peak;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::command::{At, Author, Command, MAX_CLIP_TICKS, NoteSpec, Session, Transaction};
use crate::model::routing::Msg;
use crate::model::{
    ClipId, Meter, MidiLane, MidiPoint, MidiShape, Project, ScenePass, TimelinePass, TrackId,
    bar_ticks,
};

/// Notes as they were played: start, end, key, velocity (ticks may be
/// fractions; a count-in may make them negative).
type Played = (f64, f64, u8, u8);

/// A take in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Take {
    pub track: TrackId,
    notes: Vec<Played>,
    controls: Vec<(f64, MidiLane, i16)>,
    held: HashMap<u8, (f64, u8)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    pub track: TrackId,
    pub bars: u32,
    pub notes: Vec<NoteSpec>,
    pub lanes: BTreeMap<MidiLane, Vec<MidiPoint>>,
}

#[derive(Clone, Debug)]
pub(crate) enum Destination {
    Studio(TrackId, Arc<()>),
    Scene(Arc<ScenePass>),
    Timeline(Arc<TimelinePass>),
}

impl Destination {
    pub(crate) fn matches(&self, project: &Project) -> bool {
        match self {
            Self::Studio(track, owner) => project
                .track(*track)
                .is_some_and(|t| Arc::ptr_eq(&t.allocation, owner)),
            Self::Scene(pass) => pass.matches(project),
            Self::Timeline(pass) => pass.matches(project),
        }
    }
}

/// Keep the captured tracks and their frozen destinations together until commit.
#[derive(Clone, Debug)]
pub struct FinishedPass {
    destination: Destination,
    recordings: Vec<Capture>,
}

#[derive(Clone, Debug)]
enum Capture {
    Clip(Recording),
    Timeline(timeline::Recorded),
    Audio(TrackId, crate::model::SceneId, audio::Part),
}

impl FinishedPass {
    /// Allocate fresh clip IDs only after preceding edits have reached the conductor.
    pub(crate) fn into_edit(self, number: u32, mut next_id: u32) -> (Destination, Transaction) {
        let mut cmds = Vec::new();
        for recording in self.recordings {
            let recording = match recording {
                Capture::Timeline(recorded) => {
                    recorded.place(&mut cmds, number, &mut next_id);
                    continue;
                }
                Capture::Audio(track, scene, audio) => {
                    let clip = ClipId(next_id);
                    next_id += 1;
                    cmds.push(audio.command(track, number));
                    cmds.push(Command::SetSceneClip {
                        scene,
                        track,
                        clip: Some(clip),
                    });
                    continue;
                }
                Capture::Clip(recording) => recording,
            };
            let Recording {
                track,
                bars,
                notes,
                mut lanes,
            } = recording;
            let source = match &self.destination {
                Destination::Studio(..) | Destination::Timeline(_) => None,
                Destination::Scene(pass) => pass.slots[&track]
                    .playing
                    .as_ref()
                    .map(|(clip, _)| (clip, pass.settings.replace)),
            };
            let clip = if let Some((source, replace)) = source {
                let clip = source.id;
                if replace {
                    cmds.push(Command::WriteNotes { clip, notes });
                    for old in source.midi.iter() {
                        lanes.entry(old.lane).or_default();
                    }
                } else {
                    if !notes.is_empty() {
                        cmds.push(Command::AddNotes { clip, notes });
                    }
                    for (&lane, points) in &mut lanes {
                        let mut combined: Vec<_> = source.midi_lane(lane).collect();
                        combined.append(points);
                        *points = combined;
                    }
                }
                clip
            } else {
                let clip = ClipId(next_id);
                next_id += 1;
                cmds.push(Command::AddClip {
                    track,
                    name: Some(format!("Take {number}")),
                    bars: Some(bars),
                    notes: Some(notes),
                    launch: None,
                });
                if let Destination::Scene(pass) = &self.destination {
                    cmds.push(Command::SetSceneClip {
                        scene: pass.scene,
                        track,
                        clip: Some(clip),
                    });
                }
                clip
            };
            cmds.extend(
                lanes
                    .into_iter()
                    .map(|(lane, points)| Command::SetMidiLane {
                        clip,
                        lane,
                        points,
                        allow_tail: source.is_some(),
                    }),
            );
        }
        let tx = Transaction {
            author: Author::User,
            label: "Record".into(),
            at: At::Now,
            cmds,
        };
        (self.destination, tx)
    }
}

/// The I/O worker publishes drafts. The conductor stamps each stopped pass.
#[derive(Default)]
pub(crate) struct Monitor {
    draft: std::sync::RwLock<Option<Arc<Draft>>>,
    loop_changed: std::sync::atomic::AtomicBool,
    notice: std::sync::Mutex<Option<String>>,
    stopped: std::sync::Mutex<Vec<Stop>>,
}

struct Stop {
    scene: std::sync::Weak<ScenePass>,
    timeline: std::sync::Weak<TimelinePass>,
    at: std::time::Instant,
}

impl Monitor {
    /// Stamp the handoff so the last period includes sound between I/O polls.
    pub(crate) fn transition(
        &self,
        before: &crate::model::Performance,
        after: &crate::model::Performance,
        at: std::time::Instant,
    ) {
        let scene = before.scene_pass.as_ref().filter(|p| {
            after
                .scene_pass
                .as_ref()
                .is_none_or(|next| !Arc::ptr_eq(next, p))
        });
        let timeline = before.timeline_pass.as_ref().filter(|p| {
            after
                .timeline_pass
                .as_ref()
                .is_none_or(|next| !Arc::ptr_eq(next, p))
        });
        if scene.is_some() || timeline.is_some() {
            let mut stops = self.stopped.lock().unwrap();
            stops.retain(|stop| stop.scene.strong_count() > 0 || stop.timeline.strong_count() > 0);
            stops.push(Stop {
                scene: scene.map(Arc::downgrade).unwrap_or_default(),
                timeline: timeline.map(Arc::downgrade).unwrap_or_default(),
                at,
            });
        }
    }

    fn stopped_at(&self, destination: &Destination) -> Option<std::time::Instant> {
        let mut stopped = self.stopped.lock().unwrap();
        let index = stopped.iter().position(|stop| match destination {
            Destination::Timeline(pass) => std::ptr::eq(stop.timeline.as_ptr(), Arc::as_ptr(pass)),
            Destination::Scene(pass) => std::ptr::eq(stop.scene.as_ptr(), Arc::as_ptr(pass)),
            Destination::Studio(..) => false,
        })?;
        Some(stopped.swap_remove(index).at)
    }

    pub(crate) fn show(&self, pass: Option<&Pass>, now: u64) {
        let draft = pass.and_then(|p| p.draft(now)).map(Arc::new);
        let looped = draft
            .as_ref()
            .is_some_and(|d| matches!(&d.pass, Destination::Timeline(p) if p.looped));
        *self.draft.write().unwrap_or_else(|e| e.into_inner()) = draft;
        if looped {
            self.loop_changed
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(crate) fn loop_changed(&self) -> bool {
        self.loop_changed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub(crate) fn timeline(&self, pass: &Arc<TimelinePass>) -> Option<Arc<Draft>> {
        self.draft
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|d| matches!(&d.pass, Destination::Timeline(p) if Arc::ptr_eq(p, pass)))
            .cloned()
    }

    pub(crate) fn draft(&self, pass: &Arc<ScenePass>) -> Option<Arc<Draft>> {
        self.draft
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|d| matches!(&d.pass, Destination::Scene(p) if Arc::ptr_eq(p, pass)))
            .cloned()
    }

    pub(crate) fn failed(&self, reason: String) {
        log::error!("Could not save recording: {reason}");
        self.notify(format!("Could not save recording. {reason}"));
    }

    pub(crate) fn notify(&self, message: String) {
        *self.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
    }

    pub(crate) fn take_notice(&self) -> Option<String> {
        self.notice.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

pub(crate) struct Draft {
    pass: Destination,
    pub peaks: BTreeMap<TrackId, Vec<Peak>>,
    pub notes: BTreeMap<TrackId, Vec<DraftNote>>,
    pub playback: BTreeMap<TrackId, Vec<crate::sequencer::render::TrackPlay>>,
}

pub(crate) struct DraftNote {
    pub start: u64,
    pub end: Option<u64>,
    pub key: u8,
}

pub(crate) struct Pass {
    destination: Destination,
    takes: BTreeMap<TrackId, Take>,
    audio: Option<Result<audio::Audio, String>>,
}

impl Pass {
    pub(crate) fn begin(session: &Session) -> Option<Self> {
        let perf = &session.perf;
        if !perf.playing {
            return None;
        }
        if let Some(pass) = &perf.timeline_pass {
            return Some(Self {
                audio: None,
                destination: Destination::Timeline(pass.clone()),
                takes: pass.tracks.keys().map(|&id| (id, Take::new(id))).collect(),
            });
        }
        if let Some(pass) = &perf.scene_pass {
            return Some(Self {
                audio: None,
                destination: Destination::Scene(pass.clone()),
                takes: pass.slots.keys().map(|&id| (id, Take::new(id))).collect(),
            });
        }
        let track = session.project.track(perf.record?)?;
        Some(Self {
            audio: None,
            destination: Destination::Studio(track.id, track.allocation.clone()),
            takes: BTreeMap::from([(track.id, Take::new(track.id))]),
        })
    }

    fn draft(&self, now: u64) -> Option<Draft> {
        if matches!(self.destination, Destination::Studio(..)) {
            return None;
        };
        let notes = self
            .takes
            .iter()
            .map(|(&id, t)| {
                // A miniature has 48 columns and eight rows. Bound the worker's copy
                // independently of the duration of a take.
                let recent = t
                    .notes
                    .iter()
                    .rev()
                    .take(48 * 8)
                    .map(|&(start, end, key, _)| DraftNote {
                        start: start.round() as u64,
                        end: Some(end.round() as u64),
                        key,
                    });
                let held = t.held.iter().map(|(&key, &(start, _))| DraftNote {
                    start: start.round() as u64,
                    end: None,
                    key,
                });
                (id, recent.chain(held).collect())
            })
            .collect();
        let playback = match &self.destination {
            Destination::Timeline(pass) if pass.looped => self
                .takes
                .iter()
                .filter_map(|(&id, t)| timeline::playback(t, pass, now).map(|parts| (id, parts)))
                .collect(),
            _ => BTreeMap::new(),
        };
        Some(Draft {
            peaks: self.peaks(),
            pass: self.destination.clone(),
            playback,
            notes,
        })
    }

    pub(crate) fn active(&self, session: &Session) -> bool {
        session.perf.playing
            && match &self.destination {
                Destination::Studio(id, _) => {
                    session.perf.record == Some(*id) && self.destination.matches(&session.project)
                }
                Destination::Timeline(pass) => session
                    .perf
                    .timeline_pass
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(p, pass)),
                Destination::Scene(pass) => session
                    .perf
                    .scene_pass
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(p, pass)),
            }
    }

    pub(crate) fn record(&mut self, track: TrackId, tick: f64, msg: Msg) {
        if match &self.destination {
            Destination::Timeline(pass) => {
                tick < pass.tick(pass.first()) as f64
                    || pass.until().is_some_and(|end| tick >= end as f64)
            }
            Destination::Scene(pass) => tick < pass.start as f64,
            Destination::Studio(..) => false,
        } {
            return;
        }
        if let Some(take) = self.takes.get_mut(&track) {
            take.record(tick, msg);
        }
    }

    pub(crate) fn finish(self, end: f64, bars: Meter<'_>) -> Option<FinishedPass> {
        let clips: Vec<_> = self
            .takes
            .into_values()
            .filter_map(|take| match &self.destination {
                Destination::Studio(..) => take.finish(end, bars).map(Capture::Clip),
                Destination::Scene(pass) => {
                    take.finish_at(end, bars, Some(pass)).map(Capture::Clip)
                }
                Destination::Timeline(pass) => {
                    timeline::finish(take, end, pass).map(Capture::Timeline)
                }
            })
            .collect();
        (!clips.is_empty()).then_some(FinishedPass {
            destination: self.destination,
            recordings: clips,
        })
    }
}

pub(crate) fn clip_limit(bar: u32) -> u32 {
    MAX_CLIP_TICKS / bar * bar
}

impl Take {
    pub fn new(track: TrackId) -> Take {
        Take {
            track,
            notes: Vec::new(),
            controls: Vec::new(),
            held: HashMap::new(),
        }
    }

    /// Input channels merge on the armed track. Playback uses the track's output channel.
    pub fn record(&mut self, tick: f64, msg: Msg) {
        let (lane, value) = match msg {
            Msg::NoteOn { key, velocity, .. } => return self.note_on(tick, key, velocity),
            Msg::NoteOff { key, .. } => return self.note_off(tick, key),
            Msg::Control {
                controller, value, ..
            } => (MidiLane::Control { controller }, i16::from(value)),
            Msg::PitchBend { value, .. } => (MidiLane::PitchBend, value),
            Msg::ChannelPressure { value, .. } => (MidiLane::ChannelPressure, i16::from(value)),
            Msg::PolyPressure { key, value, .. } => {
                (MidiLane::PolyPressure { key }, i16::from(value))
            }
            Msg::Program { program, .. } => (MidiLane::Program, i16::from(program)),
            Msg::Clock | Msg::Start | Msg::Stop | Msg::Continue | Msg::SongPosition { .. } => {
                return;
            }
        };
        self.controls.push((tick, lane, value));
    }

    /// A key went down at `tick`; one still held there ends first.
    pub fn note_on(&mut self, tick: f64, key: u8, velocity: u8) {
        self.note_off(tick, key);
        self.held.insert(key, (tick, velocity.clamp(1, 127)));
    }

    pub fn note_off(&mut self, tick: f64, key: u8) {
        if let Some((start, velocity)) = self.held.remove(&key) {
            self.notes.push((start, tick.max(start), key, velocity));
        }
    }

    /// Start at the bar line of the first note or controller. Finish held keys
    /// at `end`, keep what fits, and leave an empty take out of the project.
    pub fn finish(self, end: f64, bars: Meter<'_>) -> Option<Recording> {
        self.finish_at(end, bars, None)
    }

    fn finish_notes(&mut self, end: f64) {
        for (key, (start, velocity)) in self.held.drain() {
            self.notes.push((start, end.max(start), key, velocity));
        }
        self.notes
            .sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
    }

    fn finish_at(
        mut self,
        end: f64,
        bars: Meter<'_>,
        pass: Option<&ScenePass>,
    ) -> Option<Recording> {
        self.finish_notes(end);
        let bar = bar_ticks(bars.num, bars.den);
        // A pickup before the song's start counts bars of the project's
        // time signature back from tick 0.
        let first = self
            .notes
            .first()
            .map(|n| n.0)
            .into_iter()
            .chain(self.controls.iter().map(|p| p.0))
            .min_by(f64::total_cmp)?;
        let origin = match pass {
            Some(pass) => pass.start as f64,
            None if first < 0.0 => (first / f64::from(bar)).floor() * f64::from(bar),
            None => bars.bar_start(first as u64) as f64,
        };
        let longest = clip_limit(bar);
        let playing = pass.and_then(|p| p.slots[&self.track].playing.as_ref());
        let position = |tick: f64| match playing {
            Some((clip, launch)) => {
                ((tick - *launch as f64).round() as u64 % u64::from(clip.len)) as u32
            }
            None => (tick - origin).round() as u32,
        };
        let limit = playing.map_or(longest, |(clip, _)| clip.len);
        let notes: Vec<NoteSpec> = self
            .notes
            .iter()
            .filter_map(|&(start, end, key, velocity)| {
                let mut at = position(start);
                if at >= limit {
                    return None;
                }
                if let Some(grid) = pass.and_then(|p| p.settings.grid) {
                    let nearest = at.saturating_add(grid / 2) / grid;
                    at = nearest.min((limit - 1) / grid) * grid;
                }
                let len = ((end - origin).round() as u32)
                    .saturating_sub((start - origin).round() as u32)
                    .max(1);
                Some(NoteSpec {
                    start: at,
                    len,
                    pitch: key,
                    vel: Some(velocity),
                    prob: None,
                    ratchet: None,
                    cond: None,
                })
            })
            .collect();
        let mut lanes = BTreeMap::<MidiLane, Vec<MidiPoint>>::new();
        let mut last = notes
            .iter()
            .map(|n| n.start.saturating_add(n.len))
            .max()
            .unwrap_or(0);
        for (tick, lane, value) in self.controls {
            let tick = position(tick);
            if tick < limit {
                last = last.max(tick + 1);
                lanes
                    .entry(lane)
                    .or_default()
                    .push(MidiPoint::new(tick, value, MidiShape::Step));
            }
        }
        if last == 0 {
            return None;
        }
        if pass.is_some() && playing.is_none() {
            last = last.max((end - origin).round() as u32);
        }
        let bars = last.div_ceil(bar).clamp(1, longest / bar);
        Some(Recording {
            track: self.track,
            bars,
            notes,
            lanes,
        })
    }
}
