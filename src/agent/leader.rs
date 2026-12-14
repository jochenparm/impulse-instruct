//! The band leader: the thread that owns everything about the agents. It
//! queues prompts, starts every turn on a thread of its own and carries out
//! what a landed turn decided about the band.

mod jam_run;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, tick, unbounded};

use super::handle::Queued;
use super::jam::{self, Jam};
use super::profile::{self, Profiles};
use super::schedule::{Event, Next};
use super::tools::{Effect, PluginInfo};
use super::turns::{Outcome, prompt_turn_in};
use super::{
    Activity, Answer, Asked, CANCELLED, Cancel, Handle, Input, Line, Memory, Models, Outside,
    PRODUCER, Role, SETTLE, StandIn, Status, Who, models, note, project_files, scripted_models,
    sounds, voice, wait_for_instrument,
};
use crate::audio::capture::Recording;
use crate::command::Author;
use crate::conductor;
use crate::config;
use crate::engine::params::Parameters;
use crate::engine::registry::Registry;
use crate::engine::supervisor::Supervisor;
use crate::llm::backend::{session_spent_usd, within_budget};
use crate::model::TrackId;
use crate::paths;

/// How often the band leader looks at the clock during a jam.
const TICK: Duration = Duration::from_millis(40);
/// Turns that may run at the same time.
const MAX_TURNS: usize = 6;
/// How long a sound waits for its plugin to start before it is given up.
const PLUGIN_START: Duration = Duration::from_secs(15);
/// How often the band leader looks for plugins it does not know.
const SCAN: Duration = Duration::from_secs(1);
/// What a spoken request says once another project is open.
const BEFORE: &str = "What you said was for the project before; say it again.";

fn plugins(registry: &Registry) -> Vec<PluginInfo> {
    registry
        .list()
        .iter()
        .map(|entry| PluginInfo {
            key: entry.key.clone(),
            name: entry.desc.name.clone(),
            vendor: entry.desc.vendor.clone(),
            instrument: entry.desc.is_instrument,
            midi_effect: entry.desc.is_midi_effect,
        })
        .collect()
}

type SoundJob = Box<dyn FnOnce() -> Line + Send>;

/// A turn that finished on its own thread.
enum Finished {
    Prompt(Outcome, Memory, Option<Sender<Answer>>),
    Plan(u64, Outcome),
    Compose(u64, String, Outcome),
    Touch(u64, String, Outcome),
    /// This instance returned no presets or failed. Other instances may still have a catalog.
    PresetsUnavailable(String, Option<Line>),
    /// Work beside the turns that only has something to say.
    Note(Vec<Line>),
    /// What the user said, in words, while the project of the epoch was
    /// open, and where to say whether it became a request.
    Heard(u64, Result<String, String>, Sender<Result<Asked, String>>),
    Sound(TrackId, Line),
}

/// Start the agents.  With a `stand_in` they never call a provider; without
/// a `supervisor` (no audio device) they cannot listen.
pub fn spawn(
    conductor: conductor::Handle,
    registry: Registry,
    supervisor: Option<Supervisor>,
    projects: Option<crate::projects::Handle>,
    stand_in: Option<StandIn>,
) -> Handle {
    let outside = Outside {
        projects,
        ..Outside::new(supervisor, paths::data_dir())
    };
    let live = stand_in.is_none();
    let (models, outside) = match stand_in {
        None => (models(false), outside),
        Some(StandIn::Keywords) => (models(true), outside.without_provider()),
        Some(StandIn::Script(script)) => (
            scripted_models(script.producer, script.player),
            outside.scripted(script.heard),
        ),
    };
    let mut handle = spawn_with(conductor, registry, models, outside);
    if live {
        let model = super::device_profile::producer_model();
        if config::provider_for(config::get(), &model)
            .is_some_and(|(provider, _)| crate::secrets::get(&provider.key_env).is_some())
        {
            handle.chart_model = Some(model);
        }
    }
    handle
}

/// Start the agents on models and surroundings of the caller's choosing
/// (tests script them).
pub fn spawn_with(
    conductor: conductor::Handle,
    registry: Registry,
    models: Models,
    outside: Outside,
) -> Handle {
    let (inputs, inbox) = unbounded();
    let handle = Handle {
        inputs,
        chart_model: None,
        status: Arc::new(Mutex::new(Status {
            heat: 0.5,
            ..Status::default()
        })),
    };
    let (done, finished) = unbounded();
    let mut leader = Leader::new(
        conductor,
        registry,
        models,
        outside,
        handle.status.clone(),
        done,
    );
    std::thread::Builder::new()
        .name("band-leader".into())
        .spawn(move || leader.run(inbox, finished))
        .expect("failed to spawn the band leader thread");
    handle
}

struct Leader {
    /// The project whose band this is ([`conductor::View::epoch`]).
    epoch: u64,
    conductor: conductor::Handle,
    registry: Registry,
    models: Models,
    outside: Outside,
    /// The project revision each agent saw when its last jam turn began.
    seen: BTreeMap<String, u64>,
    /// Plugins a profile was asked for in this session, written or not.
    asked: BTreeSet<String>,
    /// Plugins with a stored catalog or a discovery request in flight.
    indexed: BTreeSet<String>,
    /// The last instance tried on each track, including runs that returned no presets.
    tried_banks: BTreeMap<TrackId, Weak<Parameters>>,
    /// The revision up to which the user's parameter moves were noted.
    moved_rev: u64,
    scanned: Instant,
    status: Arc<Mutex<Status>>,
    done: Sender<Finished>,
    /// The Producer's memory; away while its prompt turn runs.
    memory: Option<Memory>,
    prompts: VecDeque<Queued>,
    /// A track appears while a sound job runs; later jobs on that track wait their turn.
    sound_jobs: BTreeMap<TrackId, VecDeque<SoundJob>>,
    heat: f32,
    jam: Option<Jam>,
    jam_generation: u64,
    last_failure: Option<Instant>,
    /// Turns running right now.
    turns: usize,
    /// The voice the user chose for the Producer, if any.
    voice: Option<String>,
}

impl Leader {
    fn new(
        conductor: conductor::Handle,
        registry: Registry,
        models: Models,
        outside: Outside,
        status: Arc<Mutex<Status>>,
        done: Sender<Finished>,
    ) -> Self {
        Self {
            epoch: conductor.view().epoch(),
            conductor,
            registry,
            models,
            outside,
            seen: BTreeMap::new(),
            asked: BTreeSet::new(),
            indexed: BTreeSet::new(),
            tried_banks: BTreeMap::new(),
            moved_rev: 0,
            scanned: Instant::now(),
            status,
            done,
            memory: Some(Memory::default()),
            prompts: VecDeque::new(),
            sound_jobs: BTreeMap::new(),
            heat: 0.5,
            jam: None,
            jam_generation: 0,
            last_failure: None,
            turns: 0,
            voice: None,
        }
    }

    fn run(&mut self, inbox: Receiver<Input>, finished: Receiver<Finished>) {
        let ticks = tick(TICK);
        loop {
            select! {
                recv(inbox) -> input => match input {
                    Ok(Input::Prompt(queued)) => self.prompts.push_back(queued),
                    Ok(Input::Jam(on, expected)) => self.set_jam(on, expected),
                    Ok(Input::Heat(heat)) => self.heat = heat,
                    Ok(Input::Section { epoch, generation, start, action }) => {
                        let view = self.conductor.view();
                        if generation == self.jam_generation && epoch == self.epoch && epoch == view.epoch() && let Some(jam) = &mut self.jam {
                            let (_, tick) = self.conductor.clock();
                            let bar = view.bars(tick).bar_of(tick.max(0.0) as u64) as u32;
                            jam.adjust(start, bar, action);
                        }
                    }
                    Ok(Input::Voice(voice)) => self.voice = voice,
                    Ok(Input::Heard(epoch, clip, heard)) => self.heard(epoch, clip, heard),
                    Err(_) => { self.stop_jam(); return; }
                },
                recv(finished) -> turn => if let Ok(turn) = turn {
                    self.turns -= 1;
                    self.finish(turn);
                },
                recv(ticks) -> _ => {}
            }
            self.follow_epoch();
            self.next_prompt();
            self.play();
            self.learn();
            self.publish();
        }
    }

    /// Another project was opened: the jam, the sound jobs waiting, the
    /// Producer's conversation, spoken requests and what was learned of the
    /// tracks were the one before's.  Prompts the user typed stay.
    fn follow_epoch(&mut self) {
        let view = self.conductor.view();
        if view.epoch() == self.epoch {
            return;
        }
        self.epoch = view.epoch();
        self.update(|status| status.turns.clear());
        // A spoken request was for the project it was said in, and says so
        // where it was asked; a typed one stays.
        let (spoken, typed) = std::mem::take(&mut self.prompts)
            .into_iter()
            .partition::<Vec<_>, _>(|queued| queued.prompt.ends_with(voice::SPOKEN));
        self.prompts = typed.into();
        for reply in spoken.iter().filter_map(|queued| queued.reply.as_ref()) {
            let _ = reply.send((false, vec![note(BEFORE)]));
        }
        if !spoken.is_empty() {
            self.say(vec![note(BEFORE)]);
        }
        if self.stop_jam() {
            self.say(vec![note("The jam stopped: another project is open.")]);
        }
        // A job under way finds the project changed and leaves it alone.
        self.sound_jobs.values_mut().for_each(VecDeque::clear);
        if self.memory.is_some() {
            self.memory = Some(Memory::default());
        }
        self.seen.clear();
        self.tried_banks.clear();
        self.moved_rev = view.session.project.rev;
    }

    fn update<R>(&self, change: impl FnOnce(&mut Status) -> R) -> R {
        change(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn say(&self, lines: Vec<Line>) {
        for line in &lines {
            log::info!("agents: {}", line.text);
        }
        self.update(|s| s.lines.extend(lines));
    }

    fn publish(&mut self) {
        let view = self.conductor.view();
        let project = &view.session.project;
        let players = jam::band(project);
        let (playing, tick) = self.conductor.clock();
        let bars = view.bars(tick);
        let sections = self
            .jam
            .as_mut()
            .map(|jam| jam.sections(project, |at| view.bars(at), playing, tick));
        let section = self.jam.as_ref().map_or(String::new(), |jam| {
            let bar = bars.bar_of(tick.max(0.0) as u64) as u32;
            let state = &jam.state;
            let next = match &state.next {
                Next::Unplanned => "planning",
                Next::Planned { .. } => "writing",
                Next::Ready => "ready",
            };
            format!(
                "bar {} of {}, next section {next}",
                bar.saturating_sub(state.section_start) + 1,
                state.section_bars
            )
        });
        self.update(|s| {
            s.jam = self.jam.is_some();
            s.jam_generation = self.jam_generation;
            s.epoch = self.epoch;
            s.voice = self.voice.clone();
            s.heat = self.heat;
            s.players = players;
            s.section = section;
            s.sections = sections;
            s.turns.retain(|turn| turn.progress.strong_count() > 0);
        });
    }

    /// Run `work` on a thread of its own.
    fn start(&mut self, work: impl FnOnce() -> Finished + Send + 'static) {
        self.turns += 1;
        let done = self.done.clone();
        std::thread::Builder::new()
            .name("agent-turn".into())
            .spawn(move || {
                let _ = done.send(work());
            })
            .expect("failed to spawn an agent turn");
    }

    /// Once a second: note the parameters the user moved by hand, and have
    /// a profile written for one plugin that runs here without one.
    fn learn(&mut self) {
        if self.scanned.elapsed() < SCAN {
            return;
        }
        self.scanned = Instant::now();
        let view = self.conductor.view();
        let profiles = Profiles::at(&self.outside.home);
        let moves = view
            .log
            .iter()
            .filter(|e| e.rev > self.moved_rev && e.author == Author::User);
        for entry in moves {
            let name = entry.label.strip_prefix("Set ").unwrap_or_default();
            for (plugin, id) in entry.lines.iter().filter_map(|l| profile::moved(l)) {
                profiles.touch(plugin, id, name);
            }
        }
        self.moved_rev = view.session.project.rev;
        self.index_presets(&view.session.project);

        let running = jam::plugins_of(&view.session.project, None, self.conductor.shared());
        let unknown = running.into_iter().find_map(|(plugin, bank)| {
            let new = !self.asked.contains(&plugin) && !profiles.has(&plugin);
            bank.filter(|_| new).map(|bank| (plugin, bank))
        });
        let Some((plugin, bank)) = unknown.filter(|_| self.turns < MAX_TURNS) else {
            return;
        };
        // Asked once a session, whatever comes of it: it is a billed call.
        self.asked.insert(plugin.clone());
        let mut model = (self.models)(Role::Producer, profile::WRITER);
        if model.mock || !within_budget(config::get().budget_usd, session_spent_usd()) {
            return;
        }
        let name = self
            .registry
            .get(&plugin)
            .map_or_else(|| plugin.clone(), |entry| entry.desc.name.clone());
        self.say(vec![note(format!(
            "Reading the parameters of {name} to learn it ..."
        ))]);
        self.start(move || {
            let written =
                profile::write_profile(model.backend.as_mut(), &plugin, &name, &bank.info)
                    .and_then(|profile| profiles.save_new(&profile).map(|path| (profile, path)));
            Finished::Note(vec![note(match written {
                Ok((profile, path)) => format!(
                    "Learned {name}: {} parameters, kept in {}.",
                    profile.groups.iter().map(|g| g.params.len()).sum::<usize>(),
                    path.display()
                ),
                Err(why) => format!("Could not learn {name}: {why}."),
            })])
        });
    }

    /// The presets a running instrument ships with join the sound library,
    /// the first time the plugin is seen here.
    fn index_presets(&mut self, project: &crate::model::Project) {
        let library = sounds::Sounds::at(&self.outside.home);
        let shared = self.conductor.shared();
        self.tried_banks
            .retain(|track, bank| bank.strong_count() > 0 && project.track(*track).is_some());
        let unlisted = project.tracks.iter().find_map(|track| {
            let plugin = &track.instrument.as_ref()?.plugin;
            if self.indexed.contains(plugin) {
                return None;
            }
            let bank = Arc::downgrade(&shared.controls(track.id, plugin)?);
            if self
                .tried_banks
                .get(&track.id)
                .is_some_and(|tried| tried.ptr_eq(&bank))
            {
                return None;
            }
            if library.indexed(plugin) {
                self.indexed.insert(plugin.clone());
                return None;
            }
            Some((track.id, plugin.clone(), bank))
        });
        let Some((track, plugin, bank)) = unlisted.filter(|_| self.turns < MAX_TURNS) else {
            return;
        };
        self.indexed.insert(plugin.clone());
        self.tried_banks.insert(track, bank);
        let name = self
            .registry
            .get(&plugin)
            .map_or_else(|| plugin.clone(), |entry| entry.desc.name.clone());
        let presets = self.outside.presets.clone();
        self.start(move || {
            let listed = presets(track, &plugin)
                .and_then(|presets| Ok((library.index(&plugin, &presets)?, presets.len())));
            match listed {
                Ok((true, count)) => Finished::Note(vec![note(format!(
                    "Found {count} presets of {name}: find_sounds lists them."
                ))]),
                Ok((false, 0)) => Finished::PresetsUnavailable(plugin, None),
                Ok((false, _)) => Finished::Note(Vec::new()),
                Err(why) => Finished::PresetsUnavailable(
                    plugin,
                    Some(note(format!(
                        "Could not list the presets of {name}: {why}."
                    ))),
                ),
            }
        });
    }

    /// What the user said while holding the talk key is made into words on
    /// a thread of its own, for the project it was said in.
    fn heard(&mut self, epoch: u64, clip: Recording, heard: Sender<Result<Asked, String>>) {
        if !voice::meant(&clip) {
            return;
        }
        // Transcription is billed: a clip of a project no longer open is
        // refused first. A switch during it is caught when it is done.
        if epoch != self.conductor.view().epoch() {
            self.say(vec![note(BEFORE)]);
            let _ = heard.send(Err(BEFORE.into()));
            return;
        }
        let hear = self.outside.hear.clone();
        self.update(|s| s.hearing = true);
        self.start(move || Finished::Heard(epoch, hear(&clip), heard));
    }

    /// What the user changed since `agent` began its last jam turn, for the
    /// end of its next opening.
    fn edits(&mut self, agent: &str) -> String {
        let view = self.conductor.view();
        let now = view.session.project.rev;
        let since = self.seen.insert(agent.to_string(), now).unwrap_or(now);
        jam::user_edits(&view.log, since)
    }

    fn producer_busy(&self) -> bool {
        self.memory.is_none()
            || self
                .jam
                .as_ref()
                .is_some_and(|jam| jam.state.in_flight.iter().any(|(name, _)| name == PRODUCER))
    }

    /// Start the next waiting prompt if the Producer is free.
    fn next_prompt(&mut self) {
        // A prompt stopped while it waited never runs.
        self.prompts.retain(|queued| {
            let stopped = queued.cancel.cancelled();
            if let Some(reply) = queued.reply.as_ref().filter(|_| stopped) {
                let _ = reply.send((false, vec![note(CANCELLED)]));
            }
            !stopped
        });
        if self.prompts.is_empty() || self.producer_busy() || self.turns >= MAX_TURNS {
            return;
        }
        let (
            Some(Queued {
                prompt,
                reply,
                cancel,
            }),
            Some(mut memory),
        ) = (self.prompts.pop_front(), self.memory.take())
        else {
            return;
        };
        let mut model = (self.models)(Role::Producer, PRODUCER);
        let name = model.name.clone();
        let asked = prompt.strip_suffix(voice::SPOKEN).unwrap_or(&prompt);
        let mut lines = vec![Line {
            who: Who::You,
            text: asked.to_string(),
        }];
        memory.speaks = self.voice.is_some();
        lines.extend(model.note.take());
        let progress = self.update(|s| {
            s.busy = true;
            s.model = name;
            s.lines.extend(lines);
            s.begin(PRODUCER, Activity::Answering)
        });
        let conductor = self.conductor.clone();
        let (plugins, outside, epoch) = (plugins(&self.registry), self.outside.clone(), self.epoch);
        self.start(move || {
            let turn = (
                &conductor,
                &plugins[..],
                &outside,
                &mut memory,
                &prompt[..],
                &cancel.0,
            );
            let outcome = prompt_turn_in(Some(epoch), model.backend.as_mut(), turn, &progress);
            Finished::Prompt(outcome, memory, reply)
        });
    }

    fn sound_job(&mut self, track: TrackId, work: impl FnOnce() -> Line + Send + 'static) {
        if let Some(waiting) = self.sound_jobs.get_mut(&track) {
            waiting.push_back(Box::new(work));
        } else {
            self.sound_jobs.insert(track, VecDeque::new());
            self.start(move || Finished::Sound(track, work()));
        }
    }

    /// Give a dismissed player's tracks back in the project of `epoch`.
    fn release(&self, dismissal: &jam::Dismissal, epoch: u64) {
        if let Some(tx) = dismissal.transaction() {
            let dismissal = dismissal.clone();
            self.conductor.submit_checked(
                epoch,
                tx,
                "The player's assignments or style changed.",
                move |project| dismissal.matches(project),
            );
        }
    }

    /// Apply the effects of a completed turn, which was for the project of
    /// `epoch`: none for a project that is no longer open.
    fn band_changes(&mut self, effects: &[Effect], epoch: u64) {
        if self.conductor.view().epoch() != epoch {
            return;
        }
        let mut files = Vec::new();
        for effect in effects {
            match effect {
                Effect::CheckpointProject { .. }
                | Effect::OpenProject { .. }
                | Effect::NewProject
                | Effect::RenderTrack { .. }
                | Effect::DuplicateProject { .. } => {
                    files.push(effect.clone());
                }
                Effect::Dismiss(dismissal) => self.release(dismissal, epoch),
                Effect::Plan { .. } => {}
                Effect::SaveSound {
                    track,
                    sound,
                    instance,
                } => {
                    let (outside, conductor) = (self.outside.clone(), self.conductor.clone());
                    let registry = self.registry.clone();
                    let (track, sound, instance) = (*track, sound.clone(), instance.clone());
                    self.sound_job(track, move || {
                        // What the turn changed reaches the plugin a moment after it lands.
                        std::thread::sleep(SETTLE);
                        let name = sound.name.clone();
                        let kept = instance
                            .as_ref()
                            .ok_or_else(|| {
                                format!(
                                    "{track}'s instrument changed before the sound could be kept"
                                )
                            })
                            .and_then(|instance| {
                                sounds::keep_for(
                                    &outside,
                                    &registry,
                                    conductor.clock().0,
                                    track,
                                    sound,
                                    Some((&conductor, epoch, instance)),
                                )
                            });
                        note(match kept {
                            Ok(id) => format!("Kept the sound of {track} as \"{name}\" ({id})."),
                            Err(why) => format!("Could not keep the sound of {track}: {why}."),
                        })
                    });
                }
                Effect::Say { track, text } => {
                    // Without a chosen voice the Producer does not speak.
                    let Some(voice) = self.voice.clone() else {
                        continue;
                    };
                    let (outside, conductor) = (self.outside.clone(), self.conductor.clone());
                    let (track, text) = (*track, text.clone());
                    self.say(vec![Line {
                        who: Who::Producer,
                        text: format!("(aloud) {text}"),
                    }]);
                    self.start(move || {
                        let said =
                            (outside.synth)(&text, &voice).and_then(|speech| {
                                match conductor.view().epoch() == epoch {
                                    true => (outside.speak)(track, speech, Some(epoch)),
                                    false => Err(conductor::REPLACED.into()),
                                }
                            });
                        Finished::Note(match said {
                            Ok(()) => Vec::new(),
                            Err(why) => vec![note(format!("Could not say it: {why}."))],
                        })
                    });
                }
                Effect::LoadSound { track, plugin, id } => {
                    let (outside, conductor) = (self.outside.clone(), self.conductor.clone());
                    let (track, plugin, id) = (*track, plugin.clone(), id.clone());
                    self.sound_job(track, move || {
                        let loaded = wait_for_instrument(&conductor, track, &plugin, PLUGIN_START)
                            .and_then(|()| {
                                sounds::put_for(&outside, track, &id, Some(&plugin), Some(epoch))
                            });
                        note(match loaded {
                            Ok(()) => format!("Loaded the sound {id} on {track}."),
                            Err(why) => format!("Could not load the sound {id} on {track}: {why}."),
                        })
                    });
                }
                Effect::Device(control) => {
                    if let Err(why) = control.send(&self.conductor) {
                        self.say(vec![note(format!(
                            "Hardware parameter {} was not sent: {why}.",
                            control.change.parameter
                        ))]);
                    }
                }
            }
        }
        if let (false, Some(projects)) = (files.is_empty(), &self.outside.projects) {
            // In order, and only while the project they were asked for is open.
            let projects = projects.in_epoch(epoch);
            self.start(move || Finished::Note(project_files(&projects, files)));
        }
    }

    fn finish(&mut self, turn: Finished) {
        if let Finished::Plan(generation, outcome)
        | Finished::Compose(generation, _, outcome)
        | Finished::Touch(generation, _, outcome) = &turn
        {
            // An edit may land before Stop while its reply is still in the inbox.
            // Complete its project effects before checking which jam owns the result.
            if outcome.applied {
                self.band_changes(&outcome.effects, outcome.epoch);
            }
            if self.jam.is_none()
                || *generation != self.jam_generation
                || outcome.epoch != self.conductor.view().epoch()
            {
                return;
            }
        }
        match turn {
            Finished::Prompt(outcome, memory, reply) => {
                // A conversation about the project before is not kept.
                self.memory = Some(match outcome.epoch == self.epoch {
                    true => memory,
                    false => Memory::default(),
                });
                self.band_changes(&outcome.effects, outcome.epoch);
                self.update(|s| s.busy = false);
                if let Some(reply) = reply {
                    let _ = reply.send((outcome.applied, outcome.lines.clone()));
                }
                self.say(outcome.lines);
            }
            Finished::Plan(_, outcome) => {
                let plan = outcome.effects.iter().find_map(|e| match e {
                    Effect::Plan { scene, briefs } => Some((*scene, briefs.clone())),
                    _ => None,
                });
                match plan {
                    Some((scene, briefs)) if outcome.applied => {
                        let players = briefs.iter().map(|(p, _)| p.clone()).collect();
                        if let Some(jam) = self.jam.as_mut() {
                            jam.next_scene = Some(scene);
                            jam.briefs = briefs.into_iter().collect();
                        }
                        self.succeeded();
                        self.event(Event::Planned { players });
                    }
                    _ => {
                        self.failed();
                        self.event(Event::PlanFailed);
                    }
                }
                self.say(outcome.lines);
            }
            Finished::Compose(_, player, outcome) => {
                let view = self.conductor.view();
                let scene = self.jam.as_ref().and_then(|jam| jam.next_scene);
                if scene.is_some_and(|s| jam::composed(&view.session.project, s, &player)) {
                    self.succeeded();
                    self.event(Event::Composed { player });
                } else {
                    self.failed();
                    self.event(Event::ComposeFailed { player });
                }
                self.say(outcome.lines);
            }
            Finished::Touch(_, player, outcome) => {
                self.event(Event::Touched { player });
                self.say(outcome.lines);
            }
            Finished::PresetsUnavailable(plugin, reason) => {
                self.indexed.remove(&plugin);
                if let Some(line) = reason {
                    self.say(vec![line]);
                }
            }
            Finished::Note(lines) => self.say(lines),
            Finished::Heard(epoch, words, heard) => {
                self.update(|s| s.hearing = false);
                // Another project may be open though this thread has not
                // followed it yet: the conductor's is the one that counts.
                let open = self.conductor.view().epoch();
                let outcome = match words {
                    Ok(_) if epoch != self.epoch || epoch != open => Err(BEFORE.into()),
                    Ok(words) if words.is_empty() => Err("Heard no words.".into()),
                    Ok(words) => {
                        let (reply, answer) = crossbeam_channel::bounded(1);
                        let cancel = Cancel::default();
                        self.prompts.push_back(Queued {
                            prompt: words + voice::SPOKEN,
                            reply: Some(reply),
                            cancel: cancel.clone(),
                        });
                        Ok(Asked { answer, cancel })
                    }
                    Err(why) => Err(format!("Could not hear you: {why}.")),
                };
                if let Err(why) = &outcome {
                    self.say(vec![note(why.as_str())]);
                }
                let _ = heard.send(outcome);
            }
            Finished::Sound(track, line) => {
                self.say(vec![line]);
                if let Some(next) = self
                    .sound_jobs
                    .get_mut(&track)
                    .and_then(VecDeque::pop_front)
                {
                    self.start(move || Finished::Sound(track, next()));
                } else {
                    self.sound_jobs.remove(&track);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/jam_launch_tests.rs"]
mod jam_launch_tests;
