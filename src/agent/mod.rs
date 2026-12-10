//! The agents.  For now there is one: the Producer.
//!
//! The Producer runs on its own thread.  A prompt starts a turn
//! ([`turn::run_turn`]): the model looks at the project and calls tools on a
//! private copy; what the copy accepted is then sent to the conductor as one
//! transaction for the next bar line, labelled with the Producer's name.  So
//! an agent changes the project exactly the way the UI and the API do, with
//! the same locks, the same undo and the same log.

pub mod context;
pub mod schedule;
pub mod tools;
pub mod turn;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Sender, unbounded};

use crate::command::digest::{digest_since, summarize};
use crate::command::{At, Author, Transaction};
use crate::conductor;
use crate::config;
use crate::engine::registry::Registry;
use crate::llm::backend::HttpBackend;
use crate::llm::chat::ChatBackend;
use crate::llm::mock::MockBackend;

use context::Exchange;
use tools::{PluginInfo, World, producer_tools};
use turn::{Limits, Turn, TurnEnd, run_turn};

pub const PRODUCER: &str = "Producer";
/// Longest wait for a turn's transaction to land: a bar at the slowest
/// tempo, and then some.
const COMMIT_WAIT: Duration = Duration::from_secs(30);
/// Earlier exchanges a turn is reminded of.
const REMEMBERED: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    You,
    Producer,
    /// What happened to a turn: applied, refused, failed.
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub who: Who,
    pub text: String,
}

/// What the panel shows.
#[derive(Default)]
pub struct Status {
    pub busy: bool,
    pub lines: Vec<Line>,
    /// The model the last turn ran on.
    pub model: String,
}

/// How everyone else reaches the Producer.
#[derive(Clone)]
pub struct Handle {
    prompts: Sender<String>,
    status: Arc<Mutex<Status>>,
    cancel: Arc<AtomicBool>,
}

impl Handle {
    /// Ask the Producer for something.  Prompts are served one at a time.
    pub fn prompt(&self, text: &str) {
        if !text.trim().is_empty() {
            let _ = self.prompts.send(text.trim().to_string());
        }
    }

    /// Stop the running turn after its current round; nothing of it is applied.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn status<R>(&self, read: impl FnOnce(&Status) -> R) -> R {
        read(&self.status.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// What a turn carries over to the next.
#[derive(Default)]
pub struct Memory {
    /// The project revision the Producer last saw.
    pub seen_rev: u64,
    pub recent: VecDeque<Exchange>,
}

/// Start the Producer.  With `mock` it never calls a provider.
pub fn spawn(conductor: conductor::Handle, registry: Registry, mock: bool) -> Handle {
    let (prompts, inbox) = unbounded::<String>();
    let handle = Handle {
        prompts,
        status: Arc::default(),
        cancel: Arc::default(),
    };
    let (status, cancel) = (handle.status.clone(), handle.cancel.clone());
    let update = move |change: &dyn Fn(&mut Status)| {
        change(&mut status.lock().unwrap_or_else(|e| e.into_inner()));
    };
    std::thread::Builder::new()
        .name("producer".into())
        .spawn(move || {
            let mut memory = Memory::default();
            for prompt in inbox {
                cancel.store(false, Ordering::Relaxed);
                let (mut backend, model, note) = backend(mock);
                update(&|s| {
                    s.busy = true;
                    s.model = model.clone();
                    s.lines.push(Line {
                        who: Who::You,
                        text: prompt.clone(),
                    });
                    s.lines.extend(note.clone());
                });
                let plugins = plugins(&registry);
                let lines = take_turn(
                    backend.as_mut(),
                    &conductor,
                    &plugins,
                    &mut memory,
                    &prompt,
                    &cancel,
                );
                for line in &lines {
                    log::info!("{PRODUCER}: {}", line.text);
                }
                update(&|s| {
                    s.busy = false;
                    s.lines.extend(lines.iter().cloned());
                });
            }
        })
        .expect("failed to spawn the producer thread");
    handle
}

/// The model for this turn, its display name, and a note if it is the mock
/// because no model could be used.
fn backend(mock: bool) -> (Box<dyn ChatBackend>, String, Option<Line>) {
    let mock_backend = || Box::new(MockBackend::default()) as Box<dyn ChatBackend>;
    if mock {
        return (mock_backend(), "mock".into(), None);
    }
    let cfg = config::get();
    let id = config::role_model(cfg, &cfg.roles.producer, &config::selectable_models());
    match HttpBackend::for_model(&id, cfg) {
        Ok(backend) => (
            Box::new(backend),
            config::model_short(&id).to_string(),
            None,
        ),
        Err(err) => {
            let note = Line {
                who: Who::Note,
                text: format!("No model: {err}. The mock answers instead."),
            };
            (mock_backend(), "mock".into(), Some(note))
        }
    }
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

/// The undo label of a turn: who, and what was asked, on one short line.
pub fn label(prompt: &str) -> String {
    let asked: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = asked.chars().take(60).collect();
    let dots = if short.len() < asked.len() { "..." } else { "" };
    format!("{PRODUCER}: {short}{dots}")
}

/// Run one Producer turn for `prompt` and send what it staged to the
/// conductor.  Returns what to show the user.
pub fn take_turn(
    backend: &mut dyn ChatBackend,
    conductor: &conductor::Handle,
    plugins: &[PluginInfo],
    memory: &mut Memory,
    prompt: &str,
    cancel: &AtomicBool,
) -> Vec<Line> {
    let author = Author::Agent(PRODUCER.into());
    let view = conductor.view();
    let base = view.session.clone();
    let recent: Vec<Exchange> = memory.recent.drain(..).collect();
    let opening = context::opening(
        &summarize(&base.project, &base.perf, None),
        &digest_since(&view.log, memory.seen_rev, &author),
        &recent,
        prompt,
    );
    memory.recent.extend(recent);
    let params = |track, plugin: &str| conductor.shared().controls(track, plugin);
    let world = World {
        plugins,
        params: &params,
    };
    let turn = run_turn(
        backend,
        context::PRODUCER,
        &producer_tools(),
        &world,
        base,
        author.clone(),
        opening,
        Limits::PRODUCER,
        cancel,
    );

    let mut lines = Vec::new();
    if !turn.text.is_empty() {
        lines.push(Line {
            who: Who::Producer,
            text: turn.text.clone(),
        });
    }
    let note = |text: String| Line {
        who: Who::Note,
        text,
    };
    match &turn.end {
        TurnEnd::Done => {}
        TurnEnd::OutOfRounds => lines.push(note(format!(
            "Stopped after {} rounds; what was done until then is applied.",
            turn.rounds
        ))),
        TurnEnd::CutOff => lines.push(note("The answer was cut off; nothing was changed.".into())),
        TurnEnd::Declined => lines.push(note("The model declined; nothing was changed.".into())),
        TurnEnd::Cancelled => lines.push(note("Cancelled; nothing was changed.".into())),
        TurnEnd::Failed(err) => lines.push(note(format!(
            "The turn failed: {err}. Nothing was changed."
        ))),
    }
    lines.extend(commit(conductor, &turn, author, prompt).map(note));

    memory.seen_rev = conductor.view().session.project.rev;
    memory.recent.push_back(Exchange {
        user: prompt.to_string(),
        producer: lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    });
    while memory.recent.len() > REMEMBERED {
        memory.recent.pop_front();
    }
    lines
}

/// Send the turn's commands as one transaction for the next bar line and
/// wait for it to land.  `None` when there was nothing to send.
fn commit(
    conductor: &conductor::Handle,
    turn: &Turn,
    author: Author,
    prompt: &str,
) -> Option<String> {
    if turn.cmds.is_empty() {
        return None;
    }
    let tx = Transaction {
        author,
        label: label(prompt),
        at: At::NextBar,
        cmds: turn.cmds.clone(),
    };
    let changes = turn.cmds.len();
    Some(
        match conductor
            .submit_expecting(tx, turn.created.clone())
            .recv_timeout(COMMIT_WAIT)
        {
            Ok(Ok(_)) => format!(
                "Applied as one step ({changes} change{}).",
                if changes == 1 { "" } else { "s" }
            ),
            Ok(Err(refusal)) => format!("Not applied: {refusal}."),
            Err(_) => "Not applied: the conductor did not answer.".into(),
        },
    )
}
