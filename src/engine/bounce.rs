//! Bouncing: the song rendered offline, faster than real time, into WAV
//! files of the master and of the stems asked for.
//!
//! A bounce runs its own conductor, supervisor and engine with fresh
//! helpers, so live playback goes on meanwhile.  Each plugin starts with
//! the state it has live and hears half a second of silence before the
//! song, as live it would have, so smoothed parameters have settled.  A
//! block waits for its plugins rather than keep a period; a plugin that
//! hangs or crashes fails the bounce.  The same blocks run every time, so
//! two bounces of one song are identical, unless a plugin plays something
//! random (Surge XT drifts its oscillators, for one).
//!
//! The song plays from its start as Play would, its loop left out, and
//! ends on `to`: nothing starts from there on and every note stops there.
//! The tail after it only rings out.  Every file starts on `from`.
//!
//! The master is the mix as heard: after the master's inserts and gain and
//! the safety limiter.  A stem is what one track or bus adds to the
//! master, after its inserts, fader and pan, delay-compensated, before the
//! master's inserts and gain.  A track's sends are in its buses' stems.
//! MIDI to outboard gear is not in a bounce.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::listen::ListenRing;
use super::mix::MixPlan;
use super::registry::Registry;
use super::supervisor::{self, Config, ListenPoint, Seed, SlotKey, SlotState, Supervisor};
use super::{Engine, plan_rings};
use crate::command::{At, Author, Command, NoteSpec, Session, Transaction, apply_tx};
use crate::conductor::{self, Handle};
use crate::model::{PPQ, Project, StripRef, TrackId};
use crate::sequencer::render::{FRAME_EPSILON, samples_between, ticks_per_sample};

/// Frames each block renders.
const BLOCK: usize = 512;
/// Longest one block may take before its plugins count as hung.
const BLOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest the plugins may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest the conductor may take to start the song.
const PLAY_TIMEOUT: Duration = Duration::from_secs(5);
/// Silent blocks the plugins hear before the song, as live they would
/// have: smoothed parameters and filters settle (half a second at 48 kHz).
const PREROLL: usize = 47;
/// Seconds of ring-out after the end, unless asked otherwise.
pub const TAIL: f32 = 2.0;
/// The longest ring-out, in seconds.
pub(crate) const MAX_TAIL: f32 = 60.0;
/// Sample rates a bounce may have.
pub(crate) const RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;

/// What to bounce.
#[derive(Clone, Debug)]
pub struct Job {
    /// The project, and what plays when Play is pressed.
    pub session: Session,
    /// Song ticks: the files start on `from`, the song ends on `to`.
    pub from: u64,
    pub to: u64,
    /// Seconds after `to` in which what still sounds rings out.
    pub tail: f32,
    pub sample_rate: u32,
    pub stems: Vec<ListenPoint>,
    /// States to start the plugins with: how they sound live.
    pub seeds: Vec<Seed>,
    /// Presets to load into plugins once they run, by the ids the plugins
    /// gave them, before the song starts.
    pub presets: Vec<(SlotKey, String)>,
}

/// What an instrument starts from in a phrase.
#[derive(Clone, Copy, Debug)]
pub enum Patch<'a> {
    /// Its own default sound.
    Default,
    /// A state it saved.
    State(&'a [u8]),
    /// One of its presets, by the id it gave it.
    Preset(&'a str),
}

/// A bounce: the master and the stems asked for, stereo, all as long.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rendered {
    pub sample_rate: u32,
    pub master: Vec<[f32; 2]>,
    pub stems: Vec<(ListenPoint, Vec<[f32; 2]>)>,
}

/// `session` as a bounce plays it: stopped, from its start, once.
fn prepare(mut session: Session) -> Session {
    session.project.loop_region = None;
    let perf = &mut session.perf;
    perf.playing = false;
    perf.audition = None;
    perf.writing = None;
    perf.automation_arm = None;
    perf.retain_inputs(|_| false);
    for active in perf.active.values_mut() {
        active.launch = 0;
    }
    if let Some(song) = &mut perf.song {
        song.start = 0;
    }
    session
}

/// Why `job` cannot be bounced, if it cannot.
fn check(job: &Job) -> Result<(), String> {
    if job.to <= job.from {
        return Err(format!(
            "a bounce from tick {} cannot end on tick {}",
            job.from, job.to
        ));
    }
    if !(0.0..=MAX_TAIL).contains(&job.tail) {
        return Err(format!(
            "a tail of {} s is not between 0 and {MAX_TAIL} s",
            job.tail
        ));
    }
    if !RATES.contains(&job.sample_rate) {
        return Err(format!("cannot bounce at {} Hz", job.sample_rate));
    }
    let project = &job.session.project;
    for point in &job.stems {
        match *point {
            ListenPoint::Track(t) if project.track(t).is_none() => {
                return Err(format!("there is no track {}", t.0));
            }
            ListenPoint::Bus(b) if project.bus(b).is_none() => {
                return Err(format!("there is no bus {}", b.0));
            }
            ListenPoint::Master => return Err("the master is always bounced".into()),
            _ => {}
        }
    }
    Ok(())
}

/// The first plugin that crashed or failed, and why.
fn broken(supervisor: &Supervisor) -> Option<String> {
    let status = supervisor.status();
    let info = status
        .iter()
        .find(|s| matches!(s.state, SlotState::Crashed | SlotState::Failed))?;
    let why = info.message.as_deref().unwrap_or("it stopped");
    Some(format!("{}: {why}", info.name))
}

/// Whether the engine's plan keeps every stem in its ring.  A track the
/// plan leaves out (one without an instrument) adds nothing.
fn stems_planned(plan: &MixPlan, rings: &[(ListenPoint, Arc<ListenRing>)]) -> bool {
    let kept =
        |stem: &Option<Arc<ListenRing>>, ring| stem.as_ref().is_some_and(|s| Arc::ptr_eq(s, ring));
    rings.iter().all(|(point, ring)| match *point {
        ListenPoint::Track(t) => {
            let strip = plan.strips.iter().find(|s| s.track == t);
            strip.is_none_or(|s| kept(&s.stem, ring))
        }
        ListenPoint::Bus(b) => {
            let bus = plan.buses.iter().find(|s| s.bus == b);
            bus.is_none_or(|s| kept(&s.stem, ring))
        }
        ListenPoint::Master => true,
    })
}

/// The engine of a bounce and what it has rendered, from the song's
/// first frame on.
struct Bounce<'a> {
    engine: &'a mut Engine,
    supervisor: &'a Supervisor,
    rings: Vec<(ListenPoint, Arc<ListenRing>)>,
    out: Vec<f32>,
    master: Vec<[f32; 2]>,
    stems: Vec<Vec<[f32; 2]>>,
}

impl Bounce<'_> {
    /// Render a block and keep it.
    fn block(&mut self) -> Result<(), String> {
        let before: Vec<u64> = self.rings.iter().map(|(_, r)| r.written()).collect();
        let missed = self.engine.missed;
        self.engine.process(&mut self.out, 2, Duration::ZERO);
        if let Some(why) = broken(self.supervisor) {
            return Err(why);
        }
        if self.engine.missed != missed {
            return Err("a plugin took too long for a block".into());
        }
        self.master.extend(self.out.as_chunks::<2>().0);
        for ((stem, (_, ring)), from) in self.stems.iter_mut().zip(&self.rings).zip(before) {
            let mut new = ring.read_since(from).ok_or("a stem was overwritten")?;
            // A strip the plan leaves out adds silence.
            new.resize(BLOCK, [0.0; 2]);
            stem.extend(new);
        }
        Ok(())
    }

    /// A block of silence before the song, not kept: the same number every
    /// time.
    fn idle(&mut self) -> Result<(), String> {
        let missed = self.engine.missed;
        self.engine.process(&mut self.out, 2, Duration::ZERO);
        match broken(self.supervisor) {
            Some(why) => Err(why),
            None if self.engine.missed != missed => {
                Err("a plugin took too long for a block".into())
            }
            None => Ok(()),
        }
    }

    /// Load the preset `id` into `slot`, running blocks meanwhile: a VST3
    /// plugin takes a preset in its audio thread.
    fn load_preset(&mut self, slot: SlotKey, id: &str) -> Result<(), String> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        let loading = std::thread::spawn(move || supervisor.slot_load_preset(slot, &id));
        let until = Instant::now() + START_TIMEOUT;
        while !loading.is_finished() {
            if Instant::now() > until {
                return Err("the preset did not load in time".into());
            }
            self.idle()?;
        }
        let loaded = loading.join();
        loaded.map_err(|_| "loading the preset failed".to_string())?
    }

    /// Start every plugin and take the plan they make, without running a
    /// block.
    fn start(&mut self, wanted: usize, audio: usize) -> Result<(), String> {
        let until = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(why) = broken(self.supervisor) {
                return Err(why);
            }
            let status = self.supervisor.status();
            let running = status.iter().filter(|s| s.state == SlotState::Running);
            // The supervisor sends a plan before it shows its plugins
            // running in it.
            let all = running.count() == wanted;
            self.engine.take_messages();
            if all
                && self.engine.plan.audio.len() == audio
                && stems_planned(&self.engine.plan, &self.rings)
            {
                return Ok(());
            }
            if Instant::now() > until {
                return Err("the plugins did not start in time".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Render `job`; `progress` hears the share done, from 0 to 1.
pub fn render(
    job: &Job,
    helper: &Path,
    registry: &Registry,
    progress: &dyn Fn(f32),
) -> Result<Rendered, String> {
    check(job)?;
    let mut session = prepare(job.session.clone());
    if session.project.has_audio() {
        session.project = crate::projects::media::at_rate(&session.project, job.sample_rate)?;
    }
    let wanted = supervisor::wanted(&session.project, &Default::default()).len();
    if wanted == 0 && !session.project.has_audio() {
        return Err("nothing to bounce: no track plays a plugin".into());
    }
    let tempo = session.project.tempo.bpm;
    let known: conductor::Known = Box::new(|_| true);
    let (handle, ports, _conductor) = conductor::spawn(session, known);
    let (plans, plan_ports) = plan_rings();
    // MIDI to outboard gear has nowhere to go.
    let (midi, _outboard) = rtrb::RingBuffer::new(4096);
    let rate = f64::from(job.sample_rate);
    let shared = handle.shared().clone();
    let mut engine = Engine::new(rate, ports, shared, plan_ports, midi).with_timeout(BLOCK_TIMEOUT);
    let config = Config {
        helper: helper.to_path_buf(),
        sample_rate: job.sample_rate,
        cpu: None,
        cores: Vec::new(),
    };
    let seeds = job.seeds.clone();
    let (supervisor, thread) =
        supervisor::spawn_seeded(config, handle.clone(), registry.clone(), plans, seeds);
    let rendered = play(
        job,
        &mut engine,
        &handle,
        &supervisor,
        wanted,
        tempo,
        progress,
    );
    // The supervisor stops every helper when its last handle goes.
    drop(supervisor);
    let _ = thread.join();
    rendered
}

/// The bounce proper, once everything runs.
fn play(
    job: &Job,
    engine: &mut Engine,
    handle: &Handle,
    supervisor: &Supervisor,
    wanted: usize,
    tempo: f64,
    progress: &dyn Fn(f32),
) -> Result<Rendered, String> {
    let rings = job
        .stems
        .iter()
        .map(|&point| Ok((point, supervisor.stem(point)?)))
        .collect::<Result<Vec<_>, String>>()?;
    let mut bounce = Bounce {
        engine,
        supervisor,
        stems: vec![Vec::new(); rings.len()],
        rings,
        out: vec![0.0; BLOCK * 2],
        master: Vec::new(),
    };
    bounce.start(
        wanted,
        job.session
            .project
            .tracks
            .iter()
            .filter(|t| t.is_audio())
            .count(),
    )?;
    for (slot, id) in &job.presets {
        bounce.load_preset(*slot, id)?;
    }
    for _ in 0..PREROLL {
        bounce.idle()?;
    }
    bounce.engine.state.end_at(Some(job.to as f64));
    let start_song = Transaction {
        author: Author::User,
        label: "Bounce".into(),
        at: At::Now,
        cmds: vec![Command::Play],
    };
    match handle.submit(start_song).recv_timeout(PLAY_TIMEOUT) {
        Ok(Ok(_)) => {}
        Ok(Err(refusal)) => return Err(refusal.to_string()),
        Err(_) => return Err("the conductor did not start the song".into()),
    }
    let until = Instant::now() + PLAY_TIMEOUT;
    while !bounce.engine.state.playing {
        if Instant::now() > until {
            return Err("the song did not start".into());
        }
        std::thread::sleep(Duration::from_millis(1));
        bounce.engine.take_messages();
    }

    let rate = f64::from(job.sample_rate);
    let tail = (f64::from(job.tail) * rate).round() as usize;
    let (from, to) = (job.from as f64, job.to as f64);
    // The song frames of `from` and of the end, found as the song passes
    // them, and the frames still wanted then.
    let (mut start, mut end) = (None, None);
    let guess = (to / ticks_per_sample(tempo, rate)) as usize + tail;
    loop {
        let (n0, t0) = (bounce.master.len(), bounce.engine.state.tick());
        let playing = bounce.engine.state.playing;
        bounce.block()?;
        // A frame as the sequencer places a note on it, at the tempo each
        // part of the song between plays.
        let snap = bounce.engine.cur.as_deref();
        let frame_of = |n: usize, t: f64, tick: f64| {
            let samples = snap.map_or_else(
                || (tick - t).max(0.0) / ticks_per_sample(tempo, rate),
                |snap| samples_between(snap, t, tick, rate),
            );
            n + (samples + FRAME_EPSILON) as usize
        };
        if playing && start.is_none() && bounce.engine.state.tick() > from {
            start = Some(frame_of(n0, t0, from));
        }
        if end.is_none() && !bounce.engine.state.playing {
            // On `to`, or on the song's own end before it.
            let (n, t) = (
                bounce.engine.state.sample() as usize,
                bounce.engine.state.tick(),
            );
            start = start.or(Some(frame_of(n, t, from)));
            end = Some(frame_of(n, t, to));
        }
        let (heard, stemmed) = bounce.engine.delays();
        let lag = heard.max(stemmed);
        let total = end.map_or(guess, |e| e + tail) + lag;
        progress((bounce.master.len() as f32 / total as f32).min(1.0));
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        if bounce.master.len() < end + tail + lag {
            continue;
        }
        let length = end + tail - start;
        let cut = |all: &[[f32; 2]], lag: usize| all[start + lag..][..length].to_vec();
        let stems = bounce.rings.iter().zip(&bounce.stems);
        return Ok(Rendered {
            sample_rate: job.sample_rate,
            master: cut(&bounce.master, heard),
            stems: stems
                .map(|((point, _), part)| (*point, cut(part, stemmed)))
                .collect(),
        });
    }
}

/// A short phrase through one instrument plugin, from `patch`: `notes` in
/// ticks at 120 BPM, `seconds` long, the notes stopped at the end.
pub fn render_phrase(
    plugin: &str,
    patch: Patch<'_>,
    notes: Vec<NoteSpec>,
    seconds: f32,
    sample_rate: u32,
    helper: &Path,
    registry: &Registry,
) -> Result<Vec<[f32; 2]>, String> {
    let sound = Audition {
        plugin,
        patch,
        effect: None,
    };
    render_audition(sound, notes, seconds, sample_rate, helper, registry)
}

/// A library audition uses a private instrument and, optionally, one effect.
/// The live project's helpers and their parameter banks are never borrowed.
pub(crate) struct Audition<'a> {
    pub plugin: &'a str,
    pub patch: Patch<'a>,
    pub effect: Option<&'a str>,
}

pub(crate) fn render_audition(
    sound: Audition<'_>,
    notes: Vec<NoteSpec>,
    seconds: f32,
    sample_rate: u32,
    helper: &Path,
    registry: &Registry,
) -> Result<Vec<[f32; 2]>, String> {
    let Audition {
        plugin,
        patch,
        effect,
    } = sound;
    if !(seconds.is_finite() && seconds > 0.0 && seconds <= 60.0) {
        return Err(format!("a phrase of {seconds} s is not between 0 and 60 s"));
    }
    let track = TrackId(0);
    let mut setup = Transaction {
        author: Author::User,
        label: "Phrase".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Phrase".into(),
                role: None,
            },
            Command::SetInstrument {
                track,
                plugin: Some(plugin.into()),
            },
            Command::AddClip {
                track,
                name: None,
                bars: Some(64),
                notes: Some(notes),
                launch: Some(true),
            },
        ],
    };
    if let Some(key) = effect {
        let entry = registry
            .get(key)
            .ok_or_else(|| format!("{key} is not installed here"))?;
        if entry.desc.is_instrument {
            return Err(format!("{} is not an effect", entry.desc.name));
        }
        setup.cmds.push(if entry.desc.is_midi_effect {
            Command::AddMidiEffect {
                track,
                plugin: key.into(),
                at: None,
            }
        } else {
            Command::AddInsert {
                strip: StripRef::Track { track },
                plugin: key.into(),
                at: None,
            }
        });
    }
    let session = apply_tx(Session::default(), &setup, 0)
        .map_err(|e| e.to_string())?
        .session;
    // 960 ticks a beat, two beats a second.
    let to = (f64::from(seconds) * 2.0 * f64::from(PPQ)).round() as u64;
    let slot = SlotKey::Instrument { track };
    let job = Job {
        session,
        from: 0,
        to: to.max(1),
        tail: 0.0,
        sample_rate,
        stems: Vec::new(),
        seeds: match patch {
            Patch::State(state) => vec![(slot, plugin.to_string(), state.to_vec())],
            Patch::Default | Patch::Preset(_) => Vec::new(),
        },
        presets: match patch {
            Patch::Preset(id) => vec![(slot, id.to_string())],
            Patch::Default | Patch::State(_) => Vec::new(),
        },
    };
    render(&job, helper, registry, &|_| {}).map(|r| r.master)
}

/// Where the timeline's last placement ends, if anything is arranged.
pub fn arranged_end(project: &Project) -> Option<u64> {
    let placements = project.tracks.iter().flat_map(|t| &t.timeline);
    placements.map(|p| u64::from(p.end())).max()
}

/// Write `frames` as a 32-bit float stereo WAV file.
pub fn write_wav(path: &Path, sample_rate: u32, frames: &[[f32; 2]]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    let data = u32::try_from(frames.len() * 8)
        .ok()
        .filter(|d| *d <= u32::MAX - 36)
        .ok_or_else(|| format!("{} would be over 4 GB", path.display()))?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).map_err(failed)?);
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    // IEEE float, two channels, eight bytes a frame.
    header.extend_from_slice(&3u16.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&(sample_rate * 8).to_le_bytes());
    header.extend_from_slice(&8u16.to_le_bytes());
    header.extend_from_slice(&32u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data.to_le_bytes());
    out.write_all(&header).map_err(failed)?;
    for [l, r] in frames {
        out.write_all(&l.to_le_bytes()).map_err(failed)?;
        out.write_all(&r.to_le_bytes()).map_err(failed)?;
    }
    out.flush().map_err(failed)
}

/// `name` fit for a file name: letters, digits, spaces, `-`, `_` and `.`,
/// at most 48 characters, never empty or hidden.
pub fn file_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') => c,
            _ => '_',
        })
        .take(48)
        .collect();
    let kept = kept.trim().trim_start_matches('.');
    if kept.is_empty() {
        "bounce".into()
    } else {
        kept.into()
    }
}

/// UTC `YYYYMMDD-HHMMSS` of `secs` since 1970.
pub fn stamp(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s) = (rest / 3_600, rest % 3_600 / 60, rest % 60);
    format!("{year:04}{month:02}{day:02}-{h:02}{m:02}{s:02}")
}

/// Where a bouncer is.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    #[default]
    Idle,
    Running {
        folder: PathBuf,
        progress: f32,
    },
    Done {
        folder: PathBuf,
        files: Vec<PathBuf>,
        seconds: f64,
        /// The master's highest sample, 1 being full scale.
        peak: f32,
    },
    Failed {
        folder: PathBuf,
        error: String,
    },
}

/// A bounce as asked for.
#[derive(Clone, Debug)]
pub struct Order {
    /// Names the folder the files go to.
    pub name: String,
    pub from: u64,
    /// The end of the timeline's arrangement when `None`.
    pub to: Option<u64>,
    pub tail: f32,
    pub sample_rate: u32,
    pub stems: Vec<ListenPoint>,
}

/// What a bounce needs of the app.
#[derive(Clone)]
pub struct Studio {
    pub helper: PathBuf,
    pub registry: Registry,
    /// The folder of export folders.
    pub exports: PathBuf,
    /// The live plugins, whose states the bounce starts with.
    pub live: Option<Supervisor>,
}

/// Bounces in the background, one at a time, for the API and the window.
#[derive(Clone, Default)]
pub struct Bouncer {
    status: Arc<Mutex<Status>>,
}

fn lock(status: &Mutex<Status>) -> MutexGuard<'_, Status> {
    status.lock().unwrap_or_else(|e| e.into_inner())
}

impl Bouncer {
    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    /// Bounce `session` (the project as it is now) into a new folder in
    /// the exports, in the background; answers with the folder.
    pub fn start(&self, session: Session, order: Order, studio: Studio) -> Result<PathBuf, String> {
        let to = match order.to {
            Some(to) => to,
            None => arranged_end(&session.project)
                .ok_or("nothing is arranged on the timeline: say where the bounce ends")?,
        };
        let mut stems = order.stems.clone();
        stems.sort();
        stems.dedup();
        let job = Job {
            session,
            from: order.from,
            to,
            tail: order.tail,
            sample_rate: order.sample_rate,
            stems,
            seeds: Vec::new(),
            presets: Vec::new(),
        };
        check(&job)?;
        let mut status = lock(&self.status);
        if matches!(*status, Status::Running { .. }) {
            return Err("a bounce is running".into());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let name = format!("{}-{}", file_name(&order.name), stamp(now.as_secs()));
        let folder = reserve_folder(&studio.exports, &name)?;
        *status = Status::Running {
            folder: folder.clone(),
            progress: 0.0,
        };
        drop(status);
        let (shared, into) = (self.status.clone(), folder.clone());
        let spawned = std::thread::Builder::new()
            .name("bounce".into())
            .spawn(move || {
                let done = bounce_into(job, &into, &studio, &shared);
                *lock(&shared) = match done {
                    Ok((files, seconds, peak)) => Status::Done {
                        folder: into,
                        files,
                        seconds,
                        peak,
                    },
                    Err(error) => {
                        log::warn!("bounce: {error}");
                        Status::Failed {
                            folder: into,
                            error,
                        }
                    }
                };
            });
        if let Err(e) = spawned {
            let error = format!("cannot start a bounce: {e}");
            *lock(&self.status) = Status::Failed {
                folder: folder.clone(),
                error: error.clone(),
            };
            return Err(error);
        }
        Ok(folder)
    }
}

/// Render `job` and write its files into `folder`: the files, the seconds
/// and the master's peak.
/// Reserve a distinct destination even when multiple app instances export in the same second.
pub(crate) fn reserve_folder(exports: &Path, name: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(exports)
        .map_err(|e| format!("cannot make {}: {e}", exports.display()))?;
    let mut folder = exports.join(name);
    for suffix in 2u64.. {
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                folder = exports.join(format!("{name}-{suffix}"));
            }
            Err(e) => return Err(format!("cannot make {}: {e}", folder.display())),
        }
    }
    Err("export folder names exhausted".into())
}

fn bounce_into(
    mut job: Job,
    folder: &Path,
    studio: &Studio,
    status: &Mutex<Status>,
) -> Result<(Vec<PathBuf>, f64, f32), String> {
    // The plugins start from the states of the project as it was copied,
    // unless another project has been opened since.
    if let Some(live) = &studio.live {
        job.seeds = live.states_for(&job.session.project)?;
    }
    let progress = |share: f32| {
        if let Status::Running { progress, .. } = &mut *lock(status) {
            *progress = share;
        }
    };
    let rendered = render(&job, &studio.helper, &studio.registry, &progress)?;
    let rate = rendered.sample_rate;
    let mut files = vec![folder.join("master.wav")];
    write_wav(&files[0], rate, &rendered.master)?;
    let project = &job.session.project;
    for (point, frames) in &rendered.stems {
        let name = match *point {
            ListenPoint::Track(t) => {
                let name = project.track(t).map_or("", |t| t.name.as_str());
                format!("track {} {name}", t.0)
            }
            ListenPoint::Bus(b) => {
                let name = project.bus(b).map_or("", |b| b.name.as_str());
                format!("bus {} {name}", b.0)
            }
            ListenPoint::Master => continue,
        };
        let path = folder.join(format!("{}.wav", file_name(&name)));
        write_wav(&path, rate, frames)?;
        files.push(path);
    }
    let peak = rendered
        .master
        .iter()
        .flatten()
        .fold(0.0f32, |m, s| m.max(s.abs()));
    let seconds = rendered.master.len() as f64 / f64::from(rate);
    Ok((files, seconds, peak))
}
