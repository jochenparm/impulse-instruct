//! The agents: the Producer and, in a jam, its players.
//!
//! One thread, the band leader, owns everything about the agents.  A prompt
//! from the user starts a Producer turn; a running jam starts turns for the
//! Producer and the players when [`schedule`] says so.  Every turn runs on
//! its own thread ([`turn::run_turn`]): the model looks at the project and
//! calls tools on a private copy, and what the copy accepted is sent to the
//! conductor as one transaction labelled with the agent's name.  So agents
//! change the project exactly the way the UI and the API do, with the same
//! locks, the same undo and the same log.

pub mod context;
pub mod device_control;
pub mod device_profile;
pub mod jam;
pub mod listen;
pub mod outside;
pub mod profile;
pub mod schedule;
pub mod sounds;
pub mod tools;
pub mod turn;
pub mod voice;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, tick, unbounded};

use crate::audio::capture::Recording;
use crate::command::digest::{digest_since, summarize};
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor;
use crate::config;
use crate::engine::params::Parameters;
use crate::engine::registry::Registry;
use crate::engine::supervisor::{ListenPoint, Supervisor};
use crate::llm::backend::{HttpBackend, session_spent_usd, within_budget};
use crate::llm::chat::ChatBackend;
use crate::llm::mock::{MockBackend, Script, ScriptBackend, Scripted};
use crate::model::{SceneId, TrackId};
use crate::paths;

use context::Exchange;
use jam::Jam;
pub use outside::{Ears, Outside, ears};
use profile::Profiles;
use schedule::{Directive, Event, Guards, JamClock, JamState, Next, Work, schedule, section_bars};
use tools::{Effect, PluginInfo, Scope, Stage, World, player_tools, producer_tools};
use turn::{Limits, TurnEnd, run_turn};

pub const PRODUCER: &str = "Producer";
/// Longest wait for a turn's transaction to land: a bar at the slowest
/// tempo, and then some.
const COMMIT_WAIT: Duration = Duration::from_secs(30);
/// How often a turn is staged again when ids moved under it.
const COMMIT_ATTEMPTS: usize = 3;
/// Earlier exchanges a Producer turn is reminded of.
const REMEMBERED: usize = 4;
/// How often the band leader looks at the clock during a jam.
const TICK: Duration = Duration::from_millis(40);
/// Turns that may run at the same time.
const MAX_TURNS: usize = 6;
/// How long after a turn landed its changes have reached the plugins.
const SETTLE: Duration = Duration::from_millis(500);
/// How long a sound waits for its plugin to start before it is given up.
const PLUGIN_START: Duration = Duration::from_secs(15);
/// How often the band leader looks for plugins it does not know.
const SCAN: Duration = Duration::from_secs(1);
/// What a stopped request says.
const CANCELLED: &str = "Cancelled; nothing was changed.";
/// What a spoken request says once another project is open.
const BEFORE: &str = "What you said was for the project before; say it again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    You,
    Producer,
    /// A player; the line names it.
    Player,
    /// What happened to a turn: applied, refused, failed.
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub who: Who,
    pub text: String,
}

fn note(text: impl Into<String>) -> Line {
    Line {
        who: Who::Note,
        text: text.into(),
    }
}

/// What an agent is doing right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    Answering,
    Planning,
    Composing,
    Touching,
    Listening,
}

struct ActiveTurn {
    agent: String,
    kind: Activity,
    /// Dropped by the worker when the turn ends.
    listening: Weak<AtomicBool>,
}

/// What the panel shows.
#[derive(Default)]
pub struct Status {
    /// The Producer is answering a prompt.
    pub busy: bool,
    pub lines: Vec<Line>,
    /// The model the Producer's last turn ran on.
    pub model: String,
    pub jam: bool,
    /// Changes on each start and stop, even within the same project and bar.
    pub jam_generation: u64,
    /// 0..=1: how often and how far a jam changes the music.
    pub heat: f32,
    pub players: Vec<String>,
    /// The scenes playing and being prepared while the jam runs.
    pub sections: Option<jam::Sections>,
    turns: Vec<ActiveTurn>,
    /// Where the jam is, in a few words.
    pub section: String,
    /// The voice the Producer speaks in; `None` = it does not speak.
    pub voice: Option<String>,
    /// What the user said is being made into words.
    pub hearing: bool,
}

impl Status {
    pub fn activity(&self, agent: &str) -> Activity {
        // A stopped jam's worker may finish after a new turn for the same agent.
        self.turns
            .iter()
            .rev()
            .filter(|turn| turn.agent == agent)
            .find_map(|turn| {
                let listening = turn.listening.upgrade()?;
                Some(if listening.load(Ordering::Relaxed) {
                    Activity::Listening
                } else {
                    turn.kind
                })
            })
            .unwrap_or_default()
    }

    fn begin(&mut self, agent: &str, kind: Activity) -> Arc<AtomicBool> {
        let listening = Arc::new(AtomicBool::new(false));
        self.turns.push(ActiveTurn {
            agent: agent.to_owned(),
            kind,
            listening: Arc::downgrade(&listening),
        });
        listening
    }
}

/// How a prompt turn ended: whether it landed (or ended well with nothing
/// to change), and what it said.
pub type Answer = (bool, Vec<Line>);

/// One request's own stop: set while the request waits, it never runs; set
/// while it runs, nothing of it lands.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// A request on its way to the Producer: how its turn ends, and its stop.
#[derive(Debug)]
pub struct Asked {
    pub answer: Receiver<Answer>,
    pub cancel: Cancel,
}

/// A prompt waiting for the Producer, with its stop and where to answer.
pub(crate) struct Queued {
    prompt: String,
    reply: Option<Sender<Answer>>,
    cancel: Cancel,
}

pub(crate) enum Input {
    Prompt(Queued),
    Jam(bool, Option<(u64, u64)>),
    Heat(f32),
    Section {
        epoch: u64,
        generation: u64,
        start: u32,
        action: jam::Adjustment,
    },
    Voice(Option<String>),
    /// A clip said while the project of the epoch was open.
    Heard(u64, Recording, Sender<Result<Asked, String>>),
}

/// How everyone else reaches the agents.
#[derive(Clone)]
pub struct Handle {
    inputs: Sender<Input>,
    status: Arc<Mutex<Status>>,
}

impl Handle {
    /// Ask the Producer for something.  Prompts are served one at a time;
    /// the stop returned is this prompt's alone.
    pub fn prompt(&self, text: &str) -> Cancel {
        self.queue(text, None)
    }

    /// Ask the Producer and hear how that turn ended, whatever else is asked
    /// meanwhile. Nothing arrives if the request is dropped unanswered.
    pub fn ask(&self, text: &str) -> Asked {
        let (reply, answer) = crossbeam_channel::bounded(1);
        let cancel = self.queue(text, Some(reply));
        Asked { answer, cancel }
    }

    fn queue(&self, text: &str, reply: Option<Sender<Answer>>) -> Cancel {
        let cancel = Cancel::default();
        if !text.trim().is_empty() {
            let _ = self.inputs.send(Input::Prompt(Queued {
                prompt: text.trim().to_string(),
                reply,
                cancel: cancel.clone(),
            }));
        }
        cancel
    }

    /// Start or stop the jam.
    pub fn jam(&self, on: bool) {
        let _ = self.inputs.send(Input::Jam(on, None));
    }

    pub(crate) fn jam_when(&self, epoch: u64, generation: u64, on: bool) {
        let _ = self.inputs.send(Input::Jam(on, Some((epoch, generation))));
    }

    pub fn set_heat(&self, heat: f32) {
        let _ = self.inputs.send(Input::Heat(heat.clamp(0.0, 1.0)));
    }

    pub fn adjust_section(&self, epoch: u64, start: u32, action: jam::Adjustment) {
        self.adjust_section_when(epoch, self.status(|s| s.jam_generation), start, action);
    }

    pub(crate) fn adjust_section_when(
        &self,
        epoch: u64,
        generation: u64,
        start: u32,
        action: jam::Adjustment,
    ) {
        let _ = self.inputs.send(Input::Section {
            epoch,
            generation,
            start,
            action,
        });
    }

    /// Choose the voice the Producer speaks in; `None` switches speech off.
    pub fn set_voice(&self, voice: Option<&str>) {
        let _ = self.inputs.send(Input::Voice(voice.map(str::to_string)));
    }

    /// What the user said while holding the talk key, with the project of
    /// `epoch` open ([`conductor::View::epoch`]): it is transcribed and
    /// becomes a prompt, unless another project is open by then. The
    /// receiver hears how that went: once the prompt is queued, that
    /// request (how its turn ends, and its stop), else why not, as the note
    /// in the Producer's lines. Nothing arrives for a clip too short to be
    /// meant.
    pub fn hear(&self, epoch: u64, clip: Recording) -> Receiver<Result<Asked, String>> {
        let (heard, outcome) = crossbeam_channel::bounded(1);
        let _ = self.inputs.send(Input::Heard(epoch, clip, heard));
        outcome
    }

    pub fn status<R>(&self, read: impl FnOnce(&Status) -> R) -> R {
        read(&self.status.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[cfg(test)]
impl Handle {
    /// A handle without a band leader: the test sets what it shows and reads
    /// what it was sent.
    pub(crate) fn detached() -> (Self, Receiver<Input>) {
        let (inputs, sent) = unbounded();
        let status = Arc::default();
        (Self { inputs, status }, sent)
    }

    pub(crate) fn show(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// What a Producer prompt turn carries over to the next.
#[derive(Default)]
pub struct Memory {
    /// The project revision the Producer last saw.
    pub seen_rev: u64,
    pub recent: VecDeque<Exchange>,
    /// Whether the user has chosen a voice, so that the Producer may speak.
    pub speaks: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Producer,
    Player,
}

/// A model for one turn.
pub struct Model {
    pub backend: Box<dyn ChatBackend + Send>,
    /// Its display name.
    pub name: String,
    /// Set when it is the mock because no model could be used.
    pub note: Option<Line>,
    /// A stand-in that cannot plan or play: the jam does not start on it.
    pub mock: bool,
}

/// Makes the model for a turn of the named agent in its role.
pub type Models = Arc<dyn Fn(Role, &str) -> Model + Send + Sync>;

/// The real thing: each role's configured model, or the mock when asked for
/// or when no model can be used.
pub fn models(mock: bool) -> Models {
    Arc::new(move |role, _agent| {
        let stand_in = |note| Model {
            backend: Box::new(MockBackend::default()),
            name: "mock".into(),
            note,
            mock: true,
        };
        if mock {
            return stand_in(None);
        }
        let cfg = config::get();
        let wanted = match role {
            Role::Producer => &cfg.roles.producer,
            Role::Player => &cfg.roles.player,
        };
        let id = config::role_model(cfg, wanted, &config::selectable_models());
        match HttpBackend::for_model(&id, cfg) {
            Ok(backend) => Model {
                backend: Box::new(backend),
                name: config::model_short(&id).to_string(),
                note: None,
                mock: false,
            },
            Err(err) => stand_in(Some(note(format!(
                "No model: {err}. The mock answers instead."
            )))),
        }
    })
}

/// Models that answer from a script ([`Script`]): each turn of a role takes
/// that role's next replies.  They may plan and play, so the jam starts on
/// them.  Profiles are not scripted: their writer gets the keyword mock.
pub fn scripted_models(producer: Vec<Scripted>, player: Vec<Scripted>) -> Models {
    let shared = |replies: Vec<Scripted>| Arc::new(Mutex::new(VecDeque::from(replies)));
    let (producer, player, mock) = (shared(producer), shared(player), models(true));
    Arc::new(move |role, agent| {
        if agent == profile::WRITER {
            return mock(role, agent);
        }
        let replies = match role {
            Role::Producer => &producer,
            Role::Player => &player,
        };
        Model {
            backend: Box::new(ScriptBackend(replies.clone())),
            name: "script".into(),
            note: None,
            mock: false,
        }
    })
}

/// What answers instead of a model provider.
pub enum StandIn {
    /// `--mock`: the keyword mock; nothing is heard or said, no jam.
    Keywords,
    /// `--mock-script`: replies and what was heard from a file.
    Script(Script),
}

fn plugins(registry: &Registry) -> Vec<PluginInfo> {
    registry
        .list()
        .iter()
        .map(|entry| PluginInfo {
            key: entry.key.clone(),
            name: entry.desc.name.clone(),
            vendor: entry.desc.vendor.clone(),
            instrument: entry.desc.is_instrument,
        })
        .collect()
}

/// The undo label of a Producer turn: who, and what was asked, on one short line.
pub fn label(prompt: &str) -> String {
    let asked: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = asked.chars().take(60).collect();
    let dots = if short.len() < asked.len() { "..." } else { "" };
    format!("{PRODUCER}: {short}{dots}")
}

/// One turn to run: whose, with which tools and limits, and how its
/// transaction lands.
pub struct Job<'a> {
    pub agent: &'a str,
    pub scope: Scope,
    pub limits: Limits,
    pub listening: &'a AtomicBool,
    pub at: At,
    pub label: String,
    /// The scene a player writes its part for, in a compose turn.
    pub scene: Option<SceneId>,
    /// Whether the Producer may speak in this turn.
    pub say: bool,
    /// The project it was asked for ([`conductor::View::epoch`]), when
    /// that was decided before the turn began: if another one is open by
    /// then, the turn does nothing.
    pub epoch: Option<u64>,
    /// The bar line a jam turn works towards; none for a prompt or a plan.
    pub due: Option<Due>,
}

/// Where a jam turn's work must have landed: `before` bars ahead of the
/// playing section's bar line, which an extension moves.
#[derive(Clone, Debug)]
pub struct Due {
    /// [`jam::Jam::due`] when the turn started.
    pub switch: Arc<AtomicU32>,
    pub before: u32,
}

impl Due {
    fn bar(&self) -> u32 {
        self.switch
            .load(Ordering::Acquire)
            .saturating_sub(self.before)
    }

    /// How long until that bar line; none while the transport is stopped.
    fn left(&self, conductor: &conductor::Handle) -> Option<Duration> {
        let bar_ticks = conductor.view().session.project.tempo.bar_ticks();
        turn::until_bar(
            conductor.shared().clock.anchor(),
            Instant::now(),
            self.bar(),
            bar_ticks,
        )
    }

    /// Too near for a turn to start: it could not finish a round in time.
    fn too_near(&self, conductor: &conductor::Handle) -> bool {
        self.left(conductor)
            .is_some_and(|t| t < turn::MARGIN + turn::LEAD)
    }
}

/// What a turn came to.
#[derive(Debug, Default)]
pub struct Outcome {
    pub lines: Vec<Line>,
    /// What the turn decided about the band; empty unless it was applied.
    pub effects: Vec<Effect>,
    /// Its transaction landed, or it ended well with nothing to change.
    pub applied: bool,
    /// The project it was for ([`conductor::View::epoch`]).
    pub epoch: u64,
}

/// Run one turn and send what it staged to the conductor.
pub fn take_turn(
    backend: &mut dyn ChatBackend,
    conductor: &conductor::Handle,
    plugins: &[PluginInfo],
    outside: &Outside,
    job: &Job<'_>,
    opening: String,
    cancel: &Arc<AtomicBool>,
) -> Outcome {
    let author = Author::Agent(job.agent.into());
    // A turn is for the project it started on: if another one is opened
    // meanwhile, nothing of it may land there.
    let view = conductor.view();
    let (epoch, base) = (view.epoch(), view.session.clone());
    drop(view);
    if job.epoch.is_some_and(|asked| asked != epoch) {
        return Outcome {
            lines: vec![note(format!("Not done: {}.", conductor::REPLACED))],
            epoch: job.epoch.unwrap_or(epoch),
            ..Outcome::default()
        };
    }
    let players = jam::band(&base.project);
    let params = |track, plugin: &str| conductor.shared().controls(track, plugin);
    let insert_params = |insert| conductor.shared().insert_controls(insert);
    let library = sounds::Sounds::at(&outside.home).list();
    // What is known about the plugins this agent can shape goes with it.
    let mine = match job.scope {
        Scope::Producer => None,
        Scope::Player => Some(job.agent),
    };
    let reach = jam::plugins_of(&base.project, mine, conductor.shared());
    let opening = opening + &profile::notes(&reach, &Profiles::at(&outside.home));
    // An agent hears the live project, which is not the copy it writes on.
    let listen = |at: ListenPoint, seconds: f32| {
        let live = conductor.view();
        let Session { project, perf } = &live.session;
        let sounds = match at {
            ListenPoint::Track(id) => project.track(id).is_some(),
            ListenPoint::Bus(id) => project.bus(id).is_some(),
            ListenPoint::Master => true,
        };
        match (perf.playing, sounds) {
            (false, _) => Err(
                "the song is stopped, so there is nothing to hear; start it and listen on \
                 your next turn"
                    .into(),
            ),
            (true, false) => Err(
                "that was made in this turn and does not sound yet; listen on your next turn"
                    .into(),
            ),
            (true, true) => {
                // At the tempo heard now: a song's own change or an outside clock.
                let bar_ticks = f64::from(project.tempo.bar_ticks());
                let rate = (conductor.shared().clock.anchor().map(|a| a.rate))
                    .filter(|&rate| rate > 0.0)
                    .unwrap_or(project.tempo.bpm * f64::from(crate::model::PPQ) / 60.0);
                (outside.ears)(at, seconds).map(|heard| (heard, (bar_ticks / rate) as f32))
            }
        }
    };
    let device_dir = outside.home.join("devices");
    let world = World {
        plugins,
        device_dir: &device_dir,
        params: &params,
        players: &players,
        listen: &listen,
        insert_params: &insert_params,
        sounds: &library,
        projects: outside.projects.as_ref(),
    };
    let stage_on = |session: Session| match job.scope {
        Scope::Producer => Stage::new(session, author.clone()),
        Scope::Player => Stage {
            scene: job.scene,
            ..Stage::for_player(session, job.agent)
        },
    };
    let (system, mut tools) = match job.scope {
        Scope::Producer => (context::PRODUCER, producer_tools()),
        Scope::Player => (context::PLAYER, player_tools()),
    };
    if job.say && job.scope == Scope::Producer {
        tools.push(tools::say_tool());
    }
    if job.scope == Scope::Producer && outside.projects.is_some() {
        tools.extend(tools::project_tools());
    }
    let stage = stage_on(base);
    let mut opening = opening;
    if stage.session.project.tracks.iter().any(|t| {
        t.midi_out.is_some()
            && (job.scope == Scope::Producer || t.owner.as_deref() == Some(job.agent))
    }) {
        match device_control::profile_overview(&device_dir) {
            Ok(profiles) if !profiles.is_empty() => {
                opening.push_str("\n\n");
                opening.push_str(&profiles);
            }
            Err(why) => log::warn!("Could not read hardware device profiles: {why}"),
            _ => {}
        }
    }
    let left = || job.due.as_ref().and_then(|due| due.left(conductor));
    let turn = run_turn(
        backend,
        system,
        &tools,
        &world,
        stage,
        opening,
        job.limits,
        cancel,
        &left,
        job.listening,
    );

    let said = match job.scope {
        Scope::Producer => Line {
            who: Who::Producer,
            text: turn.text.clone(),
        },
        Scope::Player => Line {
            who: Who::Player,
            text: format!("{}: {}", job.agent, turn.text),
        },
    };
    let mut lines: Vec<Line> = (!turn.text.is_empty())
        .then_some(said)
        .into_iter()
        .collect();
    let ended_well = matches!(
        turn.end,
        TurnEnd::Done | TurnEnd::OutOfRounds | TurnEnd::Late
    );
    match &turn.end {
        TurnEnd::Done => {}
        TurnEnd::OutOfRounds => lines.push(note(format!(
            "Stopped after {} rounds; what was done until then is applied.",
            turn.rounds
        ))),
        TurnEnd::Late => lines.push(note(
            "Stopped in time for the bar line; what was done until then is applied.",
        )),
        TurnEnd::Missed => lines.push(note(
            "The bar line passed while the model answered; nothing was changed.",
        )),
        TurnEnd::CutOff => lines.push(note("The answer was cut off; nothing was changed.")),
        TurnEnd::Declined => lines.push(note("The model declined; nothing was changed.")),
        TurnEnd::Cancelled => lines.push(note(CANCELLED)),
        TurnEnd::Failed(err) => lines.push(note(format!(
            "The turn failed: {err}. Nothing was changed."
        ))),
    }
    let has_device = turn.effects.iter().any(|e| matches!(e, Effect::Device(_)));
    // A stop after the last round still comes before anything lands.
    let stopped = || cancel.load(Ordering::Acquire);
    if ended_well && stopped() {
        lines.push(note(CANCELLED));
        return Outcome {
            lines,
            epoch,
            ..Outcome::default()
        };
    }
    if conductor.view().epoch() != epoch {
        lines.push(note(format!("Not applied: {}.", conductor::REPLACED)));
        return Outcome {
            lines,
            effects: Vec::new(),
            applied: false,
            epoch,
        };
    }
    if turn.cmds.is_empty() && !has_device {
        return Outcome {
            lines,
            effects: turn.effects,
            applied: ended_well,
            epoch,
        };
    }
    // Other turns may have landed since this one was prepared, and ids with
    // them: stage it again on the project as it is now, and again if the
    // conductor refuses it when it lands.
    let (mut cmds, mut created, mut effects) = (turn.cmds, turn.created, turn.effects);
    let changes = cmds.len();
    let mut landed = Err("the project kept changing".to_string());
    for _ in 0..COMMIT_ATTEMPTS {
        let live = conductor.view();
        if live.epoch() != epoch {
            landed = Err(conductor::REPLACED.to_string());
            break;
        }
        let fresh = stage_on(live.session.clone());
        let ids = match tools::replay(fresh, &world, &cmds, &created) {
            Ok((stage, ids)) => {
                (cmds, created) = (stage.cmds, stage.created);
                ids
            }
            Err(reason) => {
                landed = Err(reason);
                break;
            }
        };
        for effect in &mut effects {
            // An effect may name something this turn made: its id moved too.
            let id = match effect {
                Effect::Plan { scene, .. } => &mut scene.0,
                Effect::SaveSound { track, .. }
                | Effect::LoadSound { track, .. }
                | Effect::Say { track, .. } => &mut track.0,
                Effect::Device(control) => &mut control.change.track.0,
                Effect::Dismiss { .. }
                | Effect::CheckpointProject { .. }
                | Effect::OpenProject { .. }
                | Effect::NewProject
                | Effect::DuplicateProject { .. } => continue,
            };
            if let Some(&new) = ids.get(&u64::from(*id)) {
                *id = new as u32;
            }
        }
        if stopped() {
            lines.push(note(CANCELLED));
            return Outcome {
                lines,
                epoch,
                ..Outcome::default()
            };
        }
        let tx = Transaction {
            author: author.clone(),
            label: job.label.clone(),
            at: job.at,
            cmds: cmds.clone(),
        };
        // A stop that comes while the transaction waits for its bar line
        // still keeps it from landing.
        match conductor
            .submit_stoppable(tx, created.clone(), epoch, cancel.clone())
            .recv_timeout(COMMIT_WAIT)
        {
            Ok(Ok(done)) => landed = Ok(done.landing_bar),
            // Whatever the reason, another turn may have landed in between
            // and moved the ids this one names: staging it again on the
            // project as it is now either rewrites them or finds the real
            // obstacle, which the replay above then reports.
            Ok(Err(refusal)) => {
                landed = Err(refusal.to_string());
                continue;
            }
            Err(_) => landed = Err("the conductor did not answer".into()),
        }
        break;
    }
    let mut applied = landed.is_ok();
    match landed {
        Ok(bar) => {
            if changes > 0 {
                lines.push(note(format!(
                    "Applied as one step ({changes} change{}).",
                    if changes == 1 { "" } else { "s" }
                )));
            }
            if has_device {
                let ready = bar.map_or(Ok(()), |bar| {
                    conductor.wait_for_audible_bar(bar, COMMIT_WAIT)
                });
                if let Err(why) = ready.and_then(|()| {
                    if stopped() {
                        Err("turn cancelled".into())
                    } else {
                        Ok(())
                    }
                }) {
                    effects.retain(|e| !matches!(e, Effect::Device(_)));
                    applied = changes > 0 || !effects.is_empty();
                    lines.push(note(format!("Hardware changes skipped: {why}.")));
                }
            }
        }
        Err(reason) => lines.push(note(format!("Not applied: {reason}."))),
    }
    Outcome {
        lines,
        effects: if applied { effects } else { Vec::new() },
        applied,
        epoch,
    }
}

/// A Producer turn for a prompt of the user's.
pub fn prompt_turn(
    backend: &mut dyn ChatBackend,
    conductor: &conductor::Handle,
    plugins: &[PluginInfo],
    outside: &Outside,
    memory: &mut Memory,
    prompt: &str,
    cancel: &Arc<AtomicBool>,
) -> Outcome {
    let turn = (conductor, plugins, outside, memory, prompt, cancel);
    prompt_turn_in(None, backend, turn, &AtomicBool::new(false))
}

/// [`prompt_turn`] for a prompt given while the project of `epoch` was
/// open: once another one is, it does nothing.
#[allow(clippy::type_complexity)]
fn prompt_turn_in(
    epoch: Option<u64>,
    backend: &mut dyn ChatBackend,
    (conductor, plugins, outside, memory, prompt, cancel): (
        &conductor::Handle,
        &[PluginInfo],
        &Outside,
        &mut Memory,
        &str,
        &Arc<AtomicBool>,
    ),
    listening: &AtomicBool,
) -> Outcome {
    let view = conductor.view();
    let recent: Vec<Exchange> = memory.recent.drain(..).collect();
    let opening = context::opening(
        &summarize(&view.session.project, &view.session.perf, None),
        &digest_since(&view.log, memory.seen_rev, &Author::Agent(PRODUCER.into())),
        &recent,
        prompt,
    );
    memory.recent.extend(recent);
    let job = Job {
        agent: PRODUCER,
        scope: Scope::Producer,
        limits: Limits::PRODUCER,
        listening,
        at: At::NextBar,
        label: label(prompt.strip_suffix(voice::SPOKEN).unwrap_or(prompt)),
        scene: None,
        say: memory.speaks,
        epoch,
        due: None,
    };
    let outcome = take_turn(backend, conductor, plugins, outside, &job, opening, cancel);
    memory.seen_rev = conductor.view().session.project.rev;
    memory.recent.push_back(Exchange {
        user: prompt.to_string(),
        producer: outcome
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    });
    while memory.recent.len() > REMEMBERED {
        memory.recent.pop_front();
    }
    outcome
}

/// Carry out a turn's project tools in order; the first that fails ends
/// them, and once another project is open nothing more is done.
pub(crate) fn project_files(projects: &crate::projects::Handle, files: Vec<Effect>) -> Vec<Line> {
    let author = Author::Agent(PRODUCER.into());
    let mut lines = Vec::new();
    for effect in files {
        let (what, done) = match effect {
            Effect::CheckpointProject { name } => (
                format!("set the checkpoint \"{name}\""),
                projects.checkpoint(&name, author.clone()),
            ),
            Effect::OpenProject { name } => (
                format!("open \"{name}\""),
                projects.open(&name, author.clone()),
            ),
            Effect::NewProject => (
                "start a new project".into(),
                projects.new_project(author.clone()),
            ),
            Effect::DuplicateProject { name } => (
                format!("duplicate the project as \"{name}\""),
                projects.duplicate(&name, author.clone()),
            ),
            _ => continue,
        };
        match done {
            Ok(_) => lines.push(note(format!("Did {what}."))),
            Err(why) => {
                let end = if why.ends_with('.') { "" } else { "." };
                lines.push(note(format!("Could not {what}: {why}{end}")));
                break;
            }
        }
    }
    lines
}

fn check_instrument(
    conductor: &conductor::Handle,
    track: TrackId,
    plugin: &str,
) -> Result<(), String> {
    let view = conductor.view();
    match view
        .session
        .project
        .track(track)
        .and_then(|t| t.instrument.as_ref())
    {
        Some(instrument) if instrument.plugin == plugin => Ok(()),
        Some(instrument) => Err(format!(
            "{track} now has {} (expected {plugin})",
            instrument.plugin
        )),
        None => Err(format!("{track} no longer has {plugin}")),
    }
}

pub(crate) fn wait_for_instrument(
    conductor: &conductor::Handle,
    track: TrackId,
    plugin: &str,
    timeout: Duration,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        check_instrument(conductor, track, plugin)?;
        if conductor.shared().controls(track, plugin).is_some() {
            return Ok(());
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(format!("{plugin} did not start on {track} in time"));
        }
        std::thread::sleep(remaining.min(SETTLE / 5));
    }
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
    let (models, outside) = match stand_in {
        None => (models(false), outside),
        Some(StandIn::Keywords) => (models(true), outside.without_provider()),
        Some(StandIn::Script(script)) => (
            scripted_models(script.producer, script.player),
            outside.scripted(script.heard),
        ),
    };
    spawn_with(conductor, registry, models, outside)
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
                            let bar = (self.conductor.clock().1 / f64::from(view.session.project.tempo.bar_ticks())) as u32;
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
        let sections = self
            .jam
            .as_mut()
            .map(|jam| jam.sections(project, playing, tick));
        let section = self.jam.as_ref().map_or(String::new(), |jam| {
            let bar = (tick / f64::from(project.tempo.bar_ticks())) as u32;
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
            s.voice = self.voice.clone();
            s.heat = self.heat;
            s.players = players;
            s.section = section;
            s.sections = sections;
            s.turns.retain(|turn| turn.listening.strong_count() > 0);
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
        let listening = self.update(|s| {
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
            let outcome = prompt_turn_in(Some(epoch), model.backend.as_mut(), turn, &listening);
            Finished::Prompt(outcome, memory, reply)
        });
    }

    fn stop_jam(&mut self) -> bool {
        let Some(jam) = self.jam.take() else {
            return false;
        };
        jam.stopped.store(true, Ordering::Release);
        self.jam_generation += 1;
        self.update(|status| status.turns.retain(|turn| turn.kind == Activity::Answering));
        true
    }

    fn set_jam(&mut self, on: bool, expected: Option<(u64, u64)>) {
        let view = self.conductor.view();
        if expected.is_some_and(|(epoch, generation)| {
            epoch != self.epoch || epoch != view.epoch() || generation != self.jam_generation
        }) {
            return;
        }
        if !on {
            if self.stop_jam() {
                self.say(vec![note("The jam stopped.")]);
            }
            return;
        }
        if self.jam.is_some() {
            return;
        }
        if (self.models)(Role::Producer, PRODUCER).mock {
            self.say(vec![note(
                "The jam needs a real model: the mock cannot plan or play.",
            )]);
            return;
        }
        let tempo = view.session.project.tempo;
        let (playing, tick) = self.conductor.clock();
        let stopped = Arc::new(AtomicBool::new(false));
        if !playing {
            self.conductor.submit_stoppable(
                Transaction {
                    author: Author::Agent(PRODUCER.into()),
                    label: format!("{PRODUCER}: start the jam"),
                    at: At::Now,
                    cmds: vec![Command::Play],
                },
                Vec::new(),
                view.epoch(),
                stopped.clone(),
            );
        }
        let bar = if playing {
            (tick / f64::from(tempo.bar_ticks())) as u32
        } else {
            0
        };
        let state = JamState {
            section_start: bar,
            section_bars: section_bars(self.heat, tempo.bpm, tempo.num),
            ..JamState::default()
        };
        self.jam_generation += 1;
        self.jam = Some(Jam {
            epoch: view.epoch(),
            stopped,
            current_scene: jam::starting_scene(&view, tick),
            due: Arc::new(AtomicU32::new(state.switch_bar())),
            state,
            ..Jam::default()
        });
        self.last_failure = None;
        self.say(vec![note("The jam started.")]);
    }

    /// One step of the jam: ask the schedule what should start now, and do it.
    fn play(&mut self) {
        let Some((directives, clock, view)) = self.decide() else {
            return;
        };
        for directive in directives {
            self.carry_out(directive, &clock, &view);
        }
    }

    /// What the schedule says should start now, and the view it decided on.
    fn decide(&self) -> Option<(Vec<Directive>, JamClock, Arc<conductor::View>)> {
        let jam = self.jam.as_ref()?;
        let (playing, tick) = self.conductor.clock();
        if !playing {
            return None;
        }
        let view = self.conductor.view();
        let project = &view.session.project;
        let tempo = project.tempo;
        let clock = JamClock {
            bar: (tick / f64::from(tempo.bar_ticks())) as u32,
            bpm: tempo.bpm,
            beats_per_bar: tempo.num,
        };
        let guards = Guards {
            affordable: within_budget(
                config::get().budget_usd,
                session_spent_usd() + jam::SECTION_RESERVE_USD,
            ),
            failures: jam.failures,
            since_failure: self.last_failure.map_or(Duration::MAX, |at| at.elapsed()),
        };
        let players = jam::band(project);
        // A prompt turn keeps the Producer from planning at the same time.
        let mut state = jam.state.clone();
        if self.memory.is_none() {
            state.in_flight.push((PRODUCER.into(), Work::Plan));
        }
        let directives = schedule(&clock, &state, self.heat, &players, &guards);
        Some((directives, clock, view))
    }

    fn event(&mut self, event: Event) {
        if let Some(jam) = self.jam.as_mut() {
            let launched = matches!(event, Event::Launched { .. });
            jam.state = schedule::after(std::mem::take(&mut jam.state), event);
            let switch = jam.state.switch_bar();
            if launched {
                jam.due = Arc::new(AtomicU32::new(switch));
            } else {
                jam.update_due();
            }
        }
    }

    fn carry_out(&mut self, directive: Directive, clock: &JamClock, view: &conductor::View) {
        let Some(jam) = self.jam.as_ref() else { return };
        // A directive belongs to the project and run that scheduled it.
        if jam.epoch != view.epoch() {
            return;
        }
        let epoch = jam.epoch;
        let is_turn = matches!(
            directive,
            Directive::Plan | Directive::Compose { .. } | Directive::Touch { .. }
        );
        if is_turn && self.turns >= MAX_TURNS {
            return;
        }
        let conductor = self.conductor.clone();
        let generation = self.jam_generation;
        let cancel = jam.stopped.clone();
        let (plugins, outside) = (plugins(&self.registry), self.outside.clone());
        let session = view.session.clone();
        match directive {
            Directive::Plan => {
                let mut model = (self.models)(Role::Producer, PRODUCER);
                let bars = section_bars(self.heat, clock.bpm, clock.beats_per_bar);
                let opening = jam::plan_opening(&session, self.heat, bars) + &self.edits(PRODUCER);
                self.event(Event::Started {
                    agent: PRODUCER.into(),
                    work: Work::Plan,
                });
                let listening = self.update(|s| s.begin(PRODUCER, Activity::Planning));
                self.start(move || {
                    let job = Job {
                        agent: PRODUCER,
                        listening: &listening,
                        scope: Scope::Producer,
                        limits: Limits::PRODUCER,
                        at: At::Now,
                        label: format!("{PRODUCER}: plan the next section"),
                        scene: None,
                        say: false,
                        epoch: Some(epoch),
                        due: None,
                    };
                    let backend = model.backend.as_mut();
                    Finished::Plan(
                        generation,
                        take_turn(
                            backend, &conductor, &plugins, &outside, &job, opening, &cancel,
                        ),
                    )
                });
            }
            Directive::Compose { player } => {
                let (Some(scene), Some(brief)) = (jam.next_scene, jam.briefs.get(&player)) else {
                    return;
                };
                let due = Due {
                    switch: jam.due.clone(),
                    before: 0,
                };
                // Too late for this section: an extension or the next plan asks again.
                if due.too_near(&conductor) {
                    return;
                }
                let style = session
                    .project
                    .styles
                    .get(&player)
                    .cloned()
                    .unwrap_or_default();
                let opening = jam::compose_opening(&session, &player, &style, scene, brief)
                    + &self.edits(&player);
                let mut model = (self.models)(Role::Player, &player);
                self.event(Event::Started {
                    agent: player.clone(),
                    work: Work::Compose,
                });
                let listening = self.update(|s| s.begin(&player, Activity::Composing));
                self.start(move || {
                    let job = Job {
                        agent: &player,
                        listening: &listening,
                        scope: Scope::Player,
                        limits: Limits::PLAYER,
                        at: At::Now,
                        label: format!("{player}: a part for the next section"),
                        scene: Some(scene),
                        say: false,
                        epoch: Some(epoch),
                        due: Some(due),
                    };
                    let backend = model.backend.as_mut();
                    let outcome = take_turn(
                        backend, &conductor, &plugins, &outside, &job, opening, &cancel,
                    );
                    Finished::Compose(generation, player, outcome)
                });
            }
            Directive::Touch { player } => {
                let due = Due {
                    switch: jam.due.clone(),
                    before: schedule::TOUCH_CLEARANCE,
                };
                if due.too_near(&conductor) {
                    return;
                }
                let style = session
                    .project
                    .styles
                    .get(&player)
                    .cloned()
                    .unwrap_or_default();
                let opening = jam::touch_opening(&session, &player, &style) + &self.edits(&player);
                let mut model = (self.models)(Role::Player, &player);
                self.event(Event::Started {
                    agent: player.clone(),
                    work: Work::Touch,
                });
                let listening = self.update(|s| s.begin(&player, Activity::Touching));
                self.start(move || {
                    let job = Job {
                        agent: &player,
                        listening: &listening,
                        scope: Scope::Player,
                        limits: Limits::TOUCH,
                        at: At::NextBar,
                        label: format!("{player}: a touch"),
                        scene: None,
                        say: false,
                        epoch: Some(epoch),
                        due: Some(due),
                    };
                    let backend = model.backend.as_mut();
                    let outcome = take_turn(
                        backend, &conductor, &plugins, &outside, &job, opening, &cancel,
                    );
                    Finished::Touch(generation, player, outcome)
                });
            }
            Directive::Launch { at_bar } => {
                let bars = section_bars(self.heat, clock.bpm, clock.beats_per_bar);
                let scene = jam
                    .next_scene
                    .and_then(|id| session.project.scene(id))
                    .filter(|scene| !scene.clips.is_empty());
                // Planned, but nobody wrote anything: the section just goes on.
                if let Some(scene) = scene {
                    let landed = self.conductor.submit_stoppable(
                        jam::launch(scene.id, &scene.name, bars),
                        Vec::new(),
                        epoch,
                        cancel.clone(),
                    );
                    let landing = Arc::new(std::sync::OnceLock::new());
                    if let Some(jam) = self.jam.as_mut() {
                        jam.launching = Some(jam::Launch {
                            scene: scene.id,
                            start_bar: jam.state.section_start,
                            bar: at_bar,
                            owed: jam.owed().to_vec(),
                            landing: landing.clone(),
                        });
                    }
                    let status = self.status.clone();
                    // The switch lands up to a bar from now; say so if it is refused.
                    std::thread::spawn(move || {
                        let result = landed
                            .recv_timeout(COMMIT_WAIT)
                            .map_err(|why| why.to_string())
                            .and_then(|done| done.map_err(|why| why.to_string()));
                        let _ = landing.set(
                            result
                                .as_ref()
                                .ok()
                                .map(|done| done.landing_bar.unwrap_or(0)),
                        );
                        if let Err(why) = result
                            && !cancel.load(Ordering::Acquire)
                        {
                            let line = note(format!("The next section did not start: {why}."));
                            status
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .lines
                                .push(line);
                        }
                    });
                }
                if let Some(jam) = self.jam.as_mut() {
                    jam.next_scene = None;
                    jam.briefs.clear();
                }
                self.event(Event::Launched { at_bar, bars });
            }
            Directive::Extend { bars } => self.event(Event::Extended { bars }),
            Directive::Stop => {
                self.stop_jam();
                self.say(vec![note(
                    "The jam stopped: the session's spending limit is reached.",
                )]);
            }
        }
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
    fn release(&self, name: &str, epoch: u64) {
        let view = self.conductor.view();
        if let Some(release) = jam::release(&view.session.project, name) {
            // Computed on the open project; refused there if it is not that one.
            self.conductor.in_epoch(epoch).send(release);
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
                | Effect::DuplicateProject { .. } => {
                    files.push(effect.clone());
                }
                Effect::Dismiss { name } => self.release(name, epoch),
                Effect::Plan { .. } => {}
                Effect::SaveSound { track, sound } => {
                    let (outside, conductor) = (self.outside.clone(), self.conductor.clone());
                    let registry = self.registry.clone();
                    let (track, sound) = (*track, sound.clone());
                    self.sound_job(track, move || {
                        // What the turn changed reaches the plugin a moment after it lands.
                        std::thread::sleep(SETTLE);
                        let name = sound.name.clone();
                        if conductor.view().epoch() != epoch {
                            return note(format!(
                                "Did not keep \"{name}\": {}.",
                                conductor::REPLACED
                            ));
                        }
                        let kept =
                            check_instrument(&conductor, track, &sound.plugin).and_then(|()| {
                                sounds::keep(&outside, &registry, conductor.clock().0, track, sound)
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

    fn failed(&mut self) {
        if let Some(jam) = self.jam.as_mut() {
            jam.failures += 1;
        }
        self.last_failure = Some(Instant::now());
    }

    fn succeeded(&mut self) {
        if let Some(jam) = self.jam.as_mut() {
            jam.failures = 0;
        }
    }

    fn finish(&mut self, turn: Finished) {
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
            Finished::Plan(generation, outcome)
            | Finished::Compose(generation, _, outcome)
            | Finished::Touch(generation, _, outcome)
                if self.jam.is_none()
                    || generation != self.jam_generation
                    || outcome.epoch != self.conductor.view().epoch() => {}
            Finished::Plan(_, outcome) => {
                self.band_changes(&outcome.effects, outcome.epoch);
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
                self.band_changes(&outcome.effects, outcome.epoch);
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
                self.band_changes(&outcome.effects, outcome.epoch);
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
