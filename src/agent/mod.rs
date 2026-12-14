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
mod handle;
pub mod jam;
mod leader;
pub mod listen;
pub mod outside;
pub mod profile;
mod progress;
pub mod schedule;
pub mod sounds;
pub mod tools;
pub mod turn;
mod turns;
pub mod voice;

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::command::Author;
use crate::conductor;
use crate::config;
use crate::llm::backend::HttpBackend;
use crate::llm::chat::ChatBackend;
use crate::llm::mock::{MockBackend, Script, ScriptBackend, Scripted};
use crate::model::TrackId;

use context::Exchange;
pub(crate) use handle::Input;
pub use handle::{Answer, Asked, Cancel, Handle};
pub use leader::{spawn, spawn_with};
pub use outside::{Ears, Outside, ears};
pub use progress::Progress;
use tools::Effect;
pub use turns::{Due, Job, Outcome, label, prompt_turn, take_turn};

pub const PRODUCER: &str = "Producer";
/// Longest wait for a turn's transaction to land: a bar at the slowest
/// tempo, and then some.
const COMMIT_WAIT: Duration = Duration::from_secs(30);
/// How long after a turn landed its changes have reached the plugins.
const SETTLE: Duration = Duration::from_millis(500);
/// What a stopped request says.
const CANCELLED: &str = "Cancelled; nothing was changed.";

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
    progress: Weak<Progress>,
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
    /// Project the band is playing in.
    epoch: u64,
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
    fn active(&self, agent: &str) -> Option<(Activity, Arc<Progress>)> {
        // A stopped jam's worker may finish after a new turn for the same agent.
        self.turns
            .iter()
            .rev()
            .filter(|turn| turn.agent == agent)
            .find_map(|turn| Some((turn.kind, turn.progress.upgrade()?)))
    }

    pub fn activity(&self, agent: &str) -> Activity {
        match self.active(agent) {
            Some((_, progress)) if progress.listening.load(Ordering::Relaxed) => {
                Activity::Listening
            }
            Some((kind, _)) => kind,
            None => Activity::Idle,
        }
    }

    fn begin(&mut self, agent: &str, kind: Activity) -> Arc<Progress> {
        let progress = Arc::new(Progress::default());
        self.turns.push(ActiveTurn {
            agent: agent.to_owned(),
            kind,
            progress: Arc::downgrade(&progress),
        });
        progress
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
            Effect::RenderTrack { target, replace } => (
                format!(
                    "{} {}",
                    if replace { "bounce" } else { "freeze" },
                    target.name
                ),
                projects.render_track(&target, replace, author.clone()),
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
