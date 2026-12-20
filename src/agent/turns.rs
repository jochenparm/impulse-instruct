//! Taking a turn: running one on a private copy of the session, and landing
//! what it staged as one transaction.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::context::{self, Exchange};
use super::profile::{self, Profiles};
use super::tools::{self, Effect, PluginInfo, Scope, Stage, World, player_tools, producer_tools};
use super::turn::{self, Limits, TurnEnd, run_turn};
use super::{
    CANCELLED, COMMIT_WAIT, Line, Memory, Outside, PRODUCER, Who, device_control, jam, note,
    sounds, voice,
};
use crate::command::digest::{digest_since, summarize};
use crate::command::{At, Author, Session, Transaction};
use crate::conductor;
use crate::engine::supervisor::ListenPoint;
use crate::llm::chat::ChatBackend;
use crate::model::SceneId;

/// How often a turn is staged again when ids moved under it.
const COMMIT_ATTEMPTS: usize = 3;
/// Earlier exchanges a Producer turn is reminded of.
const REMEMBERED: usize = 4;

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
    pub progress: &'a super::Progress,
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
    /// The bar line, none while the section is held.
    fn bar(&self) -> Option<u32> {
        let switch = self.switch.load(Ordering::Acquire);
        (switch != super::jam::HELD).then(|| switch.saturating_sub(self.before))
    }

    /// How long until that bar line; none while the transport is stopped or
    /// the section is held.
    fn left(&self, conductor: &conductor::Handle) -> Option<Duration> {
        let bar = self.bar()?;
        let view = conductor.view();
        let anchor = conductor.shared().clock.anchor()?;
        let now = Instant::now();
        let line = view.bars(anchor.tick_at(now)).tick_of_bar(u64::from(bar));
        turn::until_bar(Some(anchor), now, line, |from, to| {
            view.seconds_between(from, to)
        })
    }

    /// Too near for a turn to start: it could not finish a round in time.
    pub(super) fn too_near(&self, conductor: &conductor::Handle) -> bool {
        self.left(conductor).is_some_and(|t| t < turn::ROUND_WINDOW)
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
                // At the tempo heard now (a song's own change or an outside
                // clock), in the bar playing now.
                let anchor = conductor.shared().clock.anchor().filter(|a| a.rate > 0.0);
                let bars = live.bars(anchor.map_or(0.0, |a| a.tick));
                let now = anchor.map_or(0, |a| a.tick.max(0.0) as u64);
                let bar_ticks = bars.ticks_per_bar(bars.bar_of(now)) as f64;
                let rate = anchor.map_or(
                    project.tempo.bpm * f64::from(crate::model::PPQ) / 60.0,
                    |a| a.rate,
                );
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
        t.frozen.is_none()
            && t.midi_out.is_some()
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
        job.progress,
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
                Effect::Dismiss(dismissal) => {
                    dismissal.remap(&ids);
                    continue;
                }
                Effect::CheckpointProject { .. }
                | Effect::OpenProject { .. }
                | Effect::NewProject
                | Effect::RenderTrack { .. }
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
            Ok(Ok(done)) => {
                for effect in &mut effects {
                    if let Effect::Dismiss(dismissal) = effect {
                        dismissal.bind_assignments(&done.committed_tracks);
                    }
                    if let Effect::SaveSound {
                        track,
                        instance,
                        sound,
                    } = effect
                        && instance.is_none()
                        && done.installed_instruments.contains_key(track)
                        && let Some(instrument) = done
                            .committed_tracks
                            .iter()
                            .find(|t| t.id == *track)
                            .and_then(|t| t.instrument.as_ref())
                        && instrument.plugin == sound.plugin
                    {
                        *instance = Some(instrument.instance());
                    }
                }
                landed = Ok(done.landing_bar);
            }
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
    prompt_turn_in(None, backend, turn, &super::Progress::default())
}

/// [`prompt_turn`] for a prompt given while the project of `epoch` was
/// open: once another one is, it does nothing.
#[allow(clippy::type_complexity)]
pub(super) fn prompt_turn_in(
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
    progress: &super::Progress,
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
        progress,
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
