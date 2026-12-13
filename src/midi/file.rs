//! Editable notes at project resolution, with the original SMF alongside them.
//! File events such as controllers, markers and SysEx are retained for export.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use midly::{
    Format, Fps, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind,
};

use crate::model::{
    Clip, ClipId, Cond, MidiFile, Note, PPQ, Placement, Project, Role, Tempo, Track, TrackColors,
    TrackId, tempo::seconds_between,
};
use crate::sequencer::{prob_hit, render::swing_tick};

/// Project ticks per file tick, as an exact ratio.
#[derive(Clone, Copy)]
struct Scale {
    num: u64,
    den: u64,
}

impl Scale {
    fn new(timing: Timing, micros: u32) -> Result<Self, String> {
        let (num, den) = match timing {
            Timing::Metrical(ppq) => (u64::from(PPQ), u64::from(ppq.as_int())),
            Timing::Timecode(fps, sub) => {
                let (fps_num, fps_den) = if fps == Fps::Fps29 {
                    (30000, 1001)
                } else {
                    (u64::from(fps.as_int()), 1)
                };
                (
                    u64::from(PPQ) * 1_000_000 * fps_den,
                    u64::from(micros) * fps_num * u64::from(sub),
                )
            }
        };
        if den == 0 {
            return Err("MIDI time division is zero".into());
        }
        Ok(Self { num, den })
    }

    fn project(self, tick: u64) -> Result<u32, String> {
        let n = u128::from(tick) * u128::from(self.num) + u128::from(self.den / 2);
        u32::try_from(n / u128::from(self.den))
            .map_err(|_| "MIDI position exceeds the project timeline".into())
    }

    fn map(self, to: Self, tick: u64) -> Result<u64, String> {
        let n = u128::from(tick) * u128::from(self.num) * u128::from(to.den);
        let d = u128::from(self.den) * u128::from(to.num);
        if n % d != 0 {
            return Err("These event positions cannot share a lossless MIDI time division".into());
        }
        u64::try_from(n / d).map_err(|_| "MIDI file is too long".into())
    }
}

const INTERNAL: Scale = Scale { num: 1, den: 1 };

struct Pair {
    note: Note,
    on: usize,
    off: usize,
}

struct Lane {
    index: usize,
    channel: u8,
    name: String,
    len: u32,
    pairs: Vec<Pair>,
}

struct Parsed<'a> {
    smf: Smf<'a>,
    scale: Scale,
    tempo: Tempo,
    micros: u32,
    lanes: Vec<Lane>,
}

impl<'a> Parsed<'a> {
    fn read(data: &'a [u8]) -> Result<Self, String> {
        let smf = Smf::parse(data).map_err(|e| format!("Invalid MIDI file: {e}"))?;
        let mut micros = None;
        let mut meter = None;
        for e in smf
            .tracks
            .iter()
            .flat_map(|t| t.iter().take_while(|e| e.delta.as_int() == 0))
        {
            match e.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(us)) if us.as_int() > 0 => {
                    micros.get_or_insert(us.as_int());
                }
                TrackEventKind::Meta(MetaMessage::TimeSignature(n, exp, _, _))
                    if (1..=32).contains(&n) && exp <= 4 =>
                {
                    meter.get_or_insert((n, 1u8 << exp));
                }
                _ => {}
            }
        }
        let micros = micros.unwrap_or(500_000);
        let (num, den) = meter.unwrap_or((4, 4));
        let tempo = Tempo {
            bpm: (60_000_000.0 / f64::from(micros)).clamp(20.0, 400.0),
            num,
            den,
            swing: 0.0,
        };
        let scale = Scale::new(smf.header.timing, micros)?;
        let mut lanes = Vec::new();
        for (index, events) in smf.tracks.iter().enumerate() {
            let mut tick = 0u64;
            let mut name = None;
            let mut channels: BTreeMap<u8, Vec<Pair>> = BTreeMap::new();
            let mut held = BTreeMap::<(u8, u8), VecDeque<_>>::new();
            for (event, e) in events.iter().enumerate() {
                tick += u64::from(e.delta.as_int());
                if let TrackEventKind::Meta(MetaMessage::TrackName(bytes)) = e.kind {
                    name.get_or_insert_with(|| String::from_utf8_lossy(bytes).into_owned());
                }
                let TrackEventKind::Midi { channel, message } = e.kind else {
                    continue;
                };
                let ch = channel.as_int();
                let lane = channels.entry(ch).or_default();
                match message {
                    MidiMessage::NoteOn { key, vel } if vel.as_int() != 0 => held
                        .entry((ch, key.as_int()))
                        .or_default()
                        .push_back((event, tick, vel.as_int())),
                    MidiMessage::NoteOff { key, .. } | MidiMessage::NoteOn { key, .. } => {
                        let pitch = key.as_int();
                        if let Some((on, start, vel)) =
                            held.get_mut(&(ch, pitch)).and_then(VecDeque::pop_front)
                        {
                            let start = scale.project(start)?;
                            let len = scale.project(tick)?.saturating_sub(start).max(1);
                            let id = u32::try_from(on + 1).map_err(|_| "Too many MIDI events")?;
                            lane.push(Pair {
                                note: Note {
                                    id,
                                    start,
                                    len,
                                    pitch,
                                    vel,
                                    prob: 1.0,
                                    ratchet: 1,
                                    cond: Cond::ALWAYS,
                                },
                                on,
                                off: event,
                            });
                        }
                    }
                    _ => {}
                }
            }
            if channels.is_empty()
                && name.is_some()
                && (index > 0 || smf.header.format == Format::SingleTrack)
            {
                channels.insert(0, Vec::new());
            }
            let name = name
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("MIDI track {}", index + 1));
            let several = channels.len() > 1;
            for (channel, mut pairs) in channels {
                pairs.sort_by_key(|p| (p.note.start, p.note.pitch, p.note.id));
                let end = pairs
                    .iter()
                    .map(|p| p.note.start.saturating_add(p.note.len))
                    .max()
                    .unwrap_or(0);
                lanes.push(Lane {
                    index,
                    channel,
                    name: if several {
                        format!("{name} · ch {}", channel + 1)
                    } else {
                        name.clone()
                    },
                    len: scale.project(tick)?.max(end).max(1),
                    pairs,
                });
            }
        }
        Ok(Self {
            smf,
            scale,
            tempo,
            micros,
            lanes,
        })
    }
}

/// Whether the first tempo change ramps from the song's start, so the
/// export writes the tempo at tick 0 as that ramp's first step.
fn ramps_from_start(project: &Project) -> bool {
    project.tempo_changes.first().is_some_and(|c| c.ramp)
}

fn lane_ids(first: u32, index: usize) -> Result<(TrackId, ClipId), String> {
    let n = u32::try_from(index)
        .ok()
        .and_then(|i| i.checked_mul(2))
        .and_then(|i| first.checked_add(i))
        .ok_or("Project track IDs exhausted")?;
    Ok((
        TrackId(n),
        ClipId(n.checked_add(1).ok_or("Project clip IDs exhausted")?),
    ))
}

pub fn import(project: &mut Project, data: &str) -> Result<(), String> {
    let raw = STANDARD
        .decode(data)
        .map_err(|e| format!("Invalid base64 MIDI data: {e}"))?;
    let parsed = Parsed::read(&raw)?;
    let first = project.next_id;
    let (next, _) = lane_ids(first, parsed.lanes.len())?;
    if project.tracks.is_empty() && project.midi_files.is_empty() {
        project.tempo = parsed.tempo;
    }
    let mut colors = TrackColors::of(&project.tracks);
    for (i, lane) in parsed.lanes.into_iter().enumerate() {
        let (id, clip) = lane_ids(first, i)?;
        let role = if lane.channel == 9 {
            Role::Drums
        } else {
            Role::Other
        };
        let mut track = Track::new(id, lane.name.clone(), role);
        track.color = colors.take();
        let notes: Vec<_> = lane.pairs.into_iter().map(|p| p.note).collect();
        let next_note = notes
            .iter()
            .map(|n| n.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("Too many MIDI notes")?;
        track.clips.push(Arc::new(Clip {
            allocation: Default::default(),
            id: clip,
            name: lane.name,
            len: lane.len,
            notes: Arc::new(notes),
            next_note,
            audio: None,
            comp: None,
            automation: Vec::new(),
            midi: Default::default(),
        }));
        track.timeline.push(Placement {
            clip,
            start: 0,
            len: lane.len,
            offset: 0,
        });
        project.tracks.push(Arc::new(track));
    }
    project.midi_files.push(Arc::new(MidiFile {
        first_id: first,
        data: data.into(),
    }));
    project.next_id = next.0;
    Ok(())
}

fn original_placement(track: &Track, clip: ClipId, lane: &Lane) -> bool {
    track.timeline.as_slice()
        == [Placement {
            clip,
            start: 0,
            len: lane.len,
            offset: 0,
        }]
}

fn untouched(project: &Project, first: u32, parsed: &Parsed<'_>) -> bool {
    project.tempo == parsed.tempo
        && project.tracks.len() == parsed.lanes.len()
        && parsed.lanes.iter().enumerate().all(|(i, lane)| {
            let Ok((id, clip)) = lane_ids(first, i) else {
                return false;
            };
            let Some(t) = project.track(id) else {
                return false;
            };
            t.name == lane.name
                && t.midi_out
                    .as_ref()
                    .is_none_or(|o| o.channel == lane.channel)
                && original_placement(t, clip, lane)
                && t.clips.iter().find(|c| c.id == clip).is_some_and(|c| {
                    c.len == lane.len && c.notes.iter().eq(lane.pairs.iter().map(|p| &p.note))
                })
        })
}

type Event<'a> = (u64, usize, TrackEventKind<'a>);
type FileTrack<'a> = Vec<Event<'a>>;

fn midi(channel: u8, message: MidiMessage) -> TrackEventKind<'static> {
    TrackEventKind::Midi {
        channel: channel.into(),
        message,
    }
}

struct OriginNotes<'a> {
    clip: ClipId,
    kept: &'a BTreeSet<u32>,
    release: &'a BTreeMap<u32, MidiMessage>,
}

fn render_track<'a>(
    out: &mut FileTrack<'a>,
    track: &Track,
    ch: u8,
    swing: f32,
    scale: Scale,
    origin: Option<OriginNotes<'_>>,
) -> Result<(), String> {
    for p in &track.timeline {
        let clip = track
            .clips
            .iter()
            .find(|c| c.id == p.clip)
            .ok_or("A timeline placement has no clip")?;
        if clip.len == 0 {
            return Err("A timeline clip has zero length".into());
        }
        // The placement begins `offset` ticks into the clip's passes.
        let len = u64::from(clip.len);
        let first = u64::from(p.offset) / len;
        let passes = (u64::from(p.offset) + u64::from(p.len)).div_ceil(len) - first;
        if clip.notes.is_empty() {
            continue;
        }
        let origin = origin.as_ref().filter(|o| o.clip == clip.id);
        if origin.is_some_and(|o| o.kept.len() == clip.notes.len()) {
            continue;
        }
        if passes.saturating_mul(clip.notes.len() as u64) > 4_000_000 {
            return Err("This placement expands to more than four million MIDI notes".into());
        }
        for pass in first..first + passes {
            let offset = i64::from(p.start) - i64::from(p.offset) + (pass * len) as i64;
            for n in clip.notes.iter() {
                if origin.is_some_and(|o| o.kept.contains(&n.id))
                    || !n.cond.plays(pass)
                    || !prob_hit(n.prob, n.id as usize, pass as u32, track.id.0)
                {
                    continue;
                }
                let repeats = n.ratchet.max(1);
                let slot = f64::from(n.len) / f64::from(repeats);
                for r in 0..repeats {
                    let start = offset
                        + (swing_tick(f64::from(n.start), swing) + f64::from(r) * slot).round()
                            as i64;
                    if start < i64::from(p.start) || start >= i64::from(p.end()) {
                        continue;
                    }
                    let start = start as u64;
                    let duration = if repeats == 1 { slot } else { slot * 0.5 };
                    let end = (start + duration.round().max(1.0) as u64).min(u64::from(p.end()));
                    out.push((
                        INTERNAL.map(scale, start)?,
                        usize::MAX - 2,
                        midi(
                            ch,
                            MidiMessage::NoteOn {
                                key: n.pitch.into(),
                                vel: n.vel.into(),
                            },
                        ),
                    ));
                    let release = match origin.and_then(|o| o.release.get(&n.id)) {
                        Some(MidiMessage::NoteOn { .. }) => MidiMessage::NoteOn {
                            key: n.pitch.into(),
                            vel: 0.into(),
                        },
                        Some(MidiMessage::NoteOff { vel, .. }) => MidiMessage::NoteOff {
                            key: n.pitch.into(),
                            vel: *vel,
                        },
                        _ => MidiMessage::NoteOff {
                            key: n.pitch.into(),
                            vel: 0.into(),
                        },
                    };
                    out.push((INTERNAL.map(scale, end)?, usize::MAX - 3, midi(ch, release)));
                }
            }
        }
    }
    Ok(())
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn output_timing(files: &[Parsed<'_>]) -> Result<Timing, String> {
    let Some(first) = files.first() else {
        return Ok(Timing::Metrical((PPQ as u16).into()));
    };
    if matches!(first.smf.header.timing, Timing::Timecode(..)) {
        if files
            .iter()
            .all(|p| p.smf.header.timing == first.smf.header.timing)
        {
            return Ok(first.smf.header.timing);
        }
        return Err("These files have different SMPTE time divisions".into());
    }
    let mut division = PPQ;
    for file in files {
        let Timing::Metrical(ppq) = file.smf.header.timing else {
            return Err("Cannot combine metrical and SMPTE event times without rounding".into());
        };
        let ppq = u32::from(ppq.as_int());
        let next = division / gcd(division, ppq) * ppq;
        if next > 32767 {
            // The original division can still represent edits on its own grid.
            if files
                .iter()
                .all(|p| p.smf.header.timing == first.smf.header.timing)
            {
                return Ok(first.smf.header.timing);
            }
            return Err("The MIDI files have no common 15-bit time division".into());
        }
        division = next;
    }
    Ok(Timing::Metrical((division as u16).into()))
}

struct Writer<'a> {
    tracks: Vec<FileTrack<'a>>,
    ends: Vec<u64>,
    scale: Scale,
    timing: Timing,
    imported: BTreeSet<TrackId>,
}

#[derive(Clone, Copy)]
struct MetaEdits {
    tempo: bool,
    meter: bool,
}

impl<'a> Writer<'a> {
    fn add_source(
        &mut self,
        project: &'a Project,
        first: u32,
        source: &Parsed<'a>,
        edits: MetaEdits,
    ) -> Result<(), String> {
        let mut lane_index = 0;
        for (index, events) in source.smf.tracks.iter().enumerate() {
            let mut out = Vec::new();
            let first_lane = lane_index;
            let mut keep_tail = false;
            let mut placed_end = 0;
            let mut skip = vec![false; events.len()];
            let mut rename = None;
            let mut channels = std::array::from_fn::<_, 16, _>(|i| Some(i as u8));
            while let Some(lane) = source.lanes.get(lane_index).filter(|l| l.index == index) {
                let (id, clip) = lane_ids(first, lane_index)?;
                lane_index += 1;
                self.imported.insert(id);
                let track = project.track(id);
                let ch = track.map(|t| t.midi_out.as_ref().map_or(lane.channel, |o| o.channel));
                channels[usize::from(lane.channel)] = ch;
                let Some((track, ch)) = track.zip(ch) else {
                    continue;
                };
                keep_tail |= original_placement(track, clip, lane);
                placed_end = placed_end.max(track.timeline.last().map_or(0, |p| p.end()));
                if track.name != lane.name {
                    rename = Some(track.name.as_bytes());
                }
                let mut kept = BTreeSet::new();
                let mut release = BTreeMap::new();
                let same_placement =
                    original_placement(track, clip, lane) && project.tempo.swing == 0.0;
                let current: BTreeMap<_, _> = track
                    .clips
                    .iter()
                    .find(|c| c.id == clip)
                    .into_iter()
                    .flat_map(|c| c.notes.iter())
                    .map(|n| (n.id, n))
                    .collect();
                for pair in &lane.pairs {
                    if same_placement && current.get(&pair.note.id) == Some(&&pair.note) {
                        kept.insert(pair.note.id);
                    } else {
                        skip[pair.on] = true;
                        skip[pair.off] = true;
                    }
                    if let TrackEventKind::Midi { message, .. } = events[pair.off].kind {
                        release.insert(pair.note.id, message);
                    }
                }
                render_track(
                    &mut out,
                    track,
                    ch,
                    project.tempo.swing,
                    self.scale,
                    Some(OriginNotes {
                        clip,
                        kept: &kept,
                        release: &release,
                    }),
                )?;
            }
            let mut tick = 0;
            let mut has_name = false;
            let file_tick = |tick| {
                if source.smf.header.timing == self.timing {
                    Ok(tick)
                } else {
                    source.scale.map(self.scale, tick)
                }
            };
            for (i, e) in events.iter().enumerate() {
                tick += u64::from(e.delta.as_int());
                if skip[i] {
                    continue;
                }
                let kind = match e.kind {
                    TrackEventKind::Midi { channel, message } => {
                        let Some(ch) = channels[usize::from(channel.as_int())] else {
                            continue;
                        };
                        midi(ch, message)
                    }
                    TrackEventKind::Meta(MetaMessage::TrackName(bytes)) => {
                        has_name = true;
                        TrackEventKind::Meta(MetaMessage::TrackName(rename.unwrap_or(bytes)))
                    }
                    // A ramp from the song's start writes the first tempo itself.
                    TrackEventKind::Meta(MetaMessage::Tempo(_))
                        if tick == 0 && (edits.tempo || ramps_from_start(project)) =>
                    {
                        continue;
                    }
                    // The project's own tempo changes replace the file's later ones.
                    TrackEventKind::Meta(MetaMessage::Tempo(_))
                        if tick > 0 && !project.tempo_changes.is_empty() =>
                    {
                        continue;
                    }
                    TrackEventKind::Meta(MetaMessage::TimeSignature(..))
                        if edits.meter && tick == 0 =>
                    {
                        continue;
                    }
                    // The project's own meter changes replace the file's later ones.
                    TrackEventKind::Meta(MetaMessage::TimeSignature(..))
                        if tick > 0 && !project.meter_changes.is_empty() =>
                    {
                        continue;
                    }
                    TrackEventKind::Meta(MetaMessage::EndOfTrack) => continue,
                    other => other,
                };
                out.push((file_tick(tick)?, i, kind));
            }
            if !has_name && let Some(name) = rename {
                out.push((0, 0, TrackEventKind::Meta(MetaMessage::TrackName(name))));
            }
            let end = if keep_tail || first_lane == lane_index {
                file_tick(tick)?
            } else {
                0
            };
            // An unedited source can end between two project ticks.
            if !keep_tail || source.scale.project(tick)? != placed_end {
                self.ends
                    .push(end.max(INTERNAL.map(self.scale, u64::from(placed_end))?));
            } else {
                self.ends.push(end);
            }
            self.tracks.push(out);
        }
        Ok(())
    }

    fn finish(mut self, format: Format) -> Result<Vec<u8>, String> {
        let mut smf = Smf::new(Header::new(format, self.timing));
        for (mut track, end) in self.tracks.drain(..).zip(self.ends) {
            track.sort_by_key(|e| (e.0, e.1));
            let end = track.last().map_or(end, |e| end.max(e.0));
            track.push((
                end,
                usize::MAX,
                TrackEventKind::Meta(MetaMessage::EndOfTrack),
            ));
            let mut last = 0;
            let mut events = Vec::with_capacity(track.len());
            for (tick, _, kind) in track {
                let delta = tick - last;
                if delta > 0x0fff_ffff {
                    return Err("A MIDI event gap exceeds the 28-bit file limit".into());
                }
                events.push(TrackEvent {
                    delta: (delta as u32).into(),
                    kind,
                });
                last = tick;
            }
            smf.tracks.push(events);
        }
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).map_err(|e| e.to_string())?;
        Ok(bytes)
    }
}

/// Write the linear placements. Unedited imports take the original byte path,
/// including running status, release velocities and unknown metadata.
pub fn export(project: &Project) -> Result<Vec<u8>, String> {
    let raw: Vec<_> = project
        .midi_files
        .iter()
        .map(|f| STANDARD.decode(&f.data))
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let parsed: Vec<_> = raw
        .iter()
        .map(|bytes| Parsed::read(bytes))
        .collect::<Result<_, _>>()?;
    if let [file] = parsed.as_slice()
        && project.tempo_changes.is_empty()
        && project.meter_changes.is_empty()
        && untouched(project, project.midi_files[0].first_id, file)
    {
        return Ok(raw.into_iter().next().unwrap());
    }
    let timing = output_timing(&parsed)?;
    let edits = MetaEdits {
        tempo: parsed
            .first()
            .is_none_or(|f| f.tempo.bpm != project.tempo.bpm),
        meter: parsed
            .first()
            .is_none_or(|f| (f.tempo.num, f.tempo.den) != (project.tempo.num, project.tempo.den)),
    };
    let micros = parsed.first().filter(|_| !edits.tempo).map_or_else(
        || {
            (60_000_000.0 / project.tempo.bpm)
                .round()
                .clamp(1.0, 16_777_215.0) as u32
        },
        |f| f.micros,
    );
    let scale = Scale::new(timing, micros)?;
    let mut writer = Writer {
        tracks: Vec::new(),
        ends: Vec::new(),
        scale,
        timing,
        imported: BTreeSet::new(),
    };
    for (f, source) in project.midi_files.iter().zip(&parsed) {
        writer.add_source(project, f.first_id, source, edits)?;
    }
    if writer.tracks.is_empty() {
        writer.tracks.push(Vec::new());
        writer.ends.push(0);
    }
    let master = &mut writer.tracks[0];
    if edits.tempo && !ramps_from_start(project) {
        master.push((
            0,
            0,
            TrackEventKind::Meta(MetaMessage::Tempo(micros.into())),
        ));
    }
    // Where the timeline changes tempo. A file has no ramps: one goes out as
    // a step a quarter, each as long as its part of the ramp.
    let (changes, base) = (&project.tempo_changes, project.tempo.bpm);
    let mut before = 0;
    for change in changes {
        let steps = (before..change.tick)
            .step_by(PPQ as usize)
            .filter(|_| change.ramp)
            .map(|at| {
                let to = at.saturating_add(PPQ).min(change.tick);
                let seconds = seconds_between(changes, base, f64::from(at), f64::from(to));
                (at, f64::from(to - at) * 60.0 / f64::from(PPQ) / seconds)
            });
        for (tick, bpm) in steps.chain([(change.tick, change.bpm)]) {
            let micros = (60_000_000.0 / bpm).round().clamp(1.0, 16_777_215.0) as u32;
            let at = INTERNAL.map(scale, u64::from(tick))?;
            master.push((
                at,
                0,
                TrackEventKind::Meta(MetaMessage::Tempo(micros.into())),
            ));
        }
        before = change.tick;
    }
    if edits.meter {
        master.push((
            0,
            1,
            TrackEventKind::Meta(MetaMessage::TimeSignature(
                project.tempo.num,
                project.tempo.den.trailing_zeros() as u8,
                24,
                8,
            )),
        ));
    }
    // Where the song changes time signature, on its bar lines.
    let meter = project.meter();
    for change in &project.meter_changes {
        let at = INTERNAL.map(scale, meter.tick_of_bar(u64::from(change.bar) - 1))?;
        master.push((
            at,
            1,
            TrackEventKind::Meta(MetaMessage::TimeSignature(
                change.num,
                change.den.trailing_zeros() as u8,
                24,
                8,
            )),
        ));
    }
    for track in &project.tracks {
        if writer.imported.contains(&track.id) {
            continue;
        }
        let ch = track
            .midi_out
            .as_ref()
            .map_or(if track.role == Role::Drums { 9 } else { 0 }, |o| o.channel);
        let mut out = vec![(
            0,
            0,
            TrackEventKind::Meta(MetaMessage::TrackName(track.name.as_bytes())),
        )];
        render_track(&mut out, track, ch, project.tempo.swing, scale, None)?;
        writer.ends.push(INTERNAL.map(
            scale,
            u64::from(track.timeline.last().map_or(0, |p| p.end())),
        )?);
        writer.tracks.push(out);
    }
    if writer.tracks.len() > u16::MAX as usize {
        return Err("Too many tracks for a MIDI file".into());
    }
    let format = match parsed.as_slice() {
        [one] if one.smf.header.format != Format::SingleTrack || writer.tracks.len() == 1 => {
            one.smf.header.format
        }
        _ => Format::Parallel,
    };
    writer.finish(format)
}
