//! One agent turn: a bounded loop of model rounds and tool calls.
//!
//! The turn works on a private copy of the session and ends with a list of
//! commands that copy accepted.  Whoever ran the turn sends them to the
//! conductor as one transaction, so a turn is one undo step and lands
//! together.  A turn that was cut off, declined, cancelled or lost its
//! backend hands back no commands: half a change is worse than none.  A
//! cancel counts before every round and again once each round returns.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::agent::tools::{Effect, Stage, World, run_tool};
use crate::command::{Command, Created};
use crate::conductor::Anchor;
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Item, Request, Stop, ToolDef};

/// How long before its bar line a turn stops, so that what it staged
/// reaches the conductor in time for that bar.
pub const MARGIN: Duration = Duration::from_millis(250);
/// A round is not started with less than this (and [`MARGIN`]) before the
/// bar line: a reply takes seconds, and one that comes after the line is
/// paid for and thrown away.
pub const LEAD: Duration = Duration::from_secs(5);
/// Time a player needs left on the clock to begin a round.
pub(super) const ROUND_WINDOW: Duration = LEAD.saturating_add(MARGIN);

/// How long until the bar line at song tick `line` after `now` by the clock
/// that runs: `seconds` from the song tick heard now to the line, as the
/// song's tempo goes (through its ramps); zero once it has passed, none
/// while the transport is stopped.
pub fn until_bar(
    anchor: Option<Anchor>,
    now: Instant,
    line: u64,
    seconds: impl Fn(f64, f64) -> f64,
) -> Option<Duration> {
    let a = anchor.filter(|a| a.rate > 0.0)?;
    Some(Duration::from_secs_f64(
        seconds(a.tick_at(now), line as f64).max(0.0),
    ))
}

/// How far one turn may go.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Round trips to the model.
    pub rounds: u8,
    /// Tool calls in total.
    pub calls: u16,
    pub max_output_tokens: u32,
}

impl Limits {
    pub const PRODUCER: Limits = Limits {
        rounds: 8,
        calls: 40,
        max_output_tokens: 4000,
    };
    /// A player writing its part for the next section.
    pub const PLAYER: Limits = Limits {
        rounds: 5,
        calls: 12,
        max_output_tokens: 8000,
    };
    /// A player's small change inside the playing section.
    pub const TOUCH: Limits = Limits {
        rounds: 2,
        calls: 3,
        max_output_tokens: 1500,
    };
}

/// Why a turn ended.
#[derive(Clone, Debug, PartialEq)]
pub enum TurnEnd {
    /// The model said it was done.
    Done,
    /// It used all its rounds or calls; what it staged until then stands.
    OutOfRounds,
    /// The bar line it worked towards came near; what it staged until then
    /// stands, and a reply that arrived later was not acted on.
    Late,
    /// The bar line passed while the model answered: what it staged would
    /// land after it, so none of it stands.
    Missed,
    /// The output limit cut an answer off.
    CutOff,
    /// The model declined.
    Declined,
    Cancelled,
    Failed(BackendError),
}

pub struct Turn {
    /// The turn's transaction, empty unless it ended `Done`, `OutOfRounds` or `Late`.
    pub cmds: Vec<Command>,
    /// What those commands created on the turn's copy, in order.
    pub created: Vec<Created>,
    /// What the turn decided about the band, kept like the commands.
    pub effects: Vec<Effect>,
    /// What the model said, across all rounds.
    pub text: String,
    /// Calls that were refused or malformed.
    pub refused: usize,
    pub rounds: u8,
    pub end: TurnEnd,
}

/// Run one turn on `stage`, the agent's private copy of the session,
/// starting from `message`. `left` is the time until the bar line the turn
/// works towards, if it has one.
#[allow(clippy::too_many_arguments)]
pub fn run_turn(
    backend: &mut dyn ChatBackend,
    system: &str,
    tools: &[ToolDef],
    world: &World<'_>,
    mut stage: Stage,
    message: String,
    limits: Limits,
    cancel: &AtomicBool,
    left: &dyn Fn() -> Option<Duration>,
    progress: &super::Progress,
) -> Turn {
    let original_tracks = stage.session.project.tracks.clone();
    let target = stage.scene.and_then(|id| {
        stage
            .session
            .project
            .scenes
            .iter()
            .find(|s| s.id == id)
            .cloned()
    });
    let mut items = vec![Item::User(message)];
    let (mut text, mut calls, mut rounds) = (String::new(), 0u16, 0u8);
    let end = loop {
        if cancel.load(Ordering::Acquire) {
            break TurnEnd::Cancelled;
        }
        if left().is_some_and(|t| t < ROUND_WINDOW) {
            break TurnEnd::Late;
        }
        if rounds == limits.rounds {
            break TurnEnd::OutOfRounds;
        }
        rounds += 1;
        let request = Request {
            system,
            tools,
            items: &items,
            max_output_tokens: limits.max_output_tokens,
        };
        let reply = backend.round(&request);
        // A stop while the model answered wins over whatever it answered.
        if cancel.load(Ordering::Acquire) {
            break TurnEnd::Cancelled;
        }
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => break TurnEnd::Failed(err),
        };
        // This reply comes too late to act on; what was staged before it
        // still lands in time, unless the line has already passed.
        match left() {
            Some(t) if t.is_zero() => break TurnEnd::Missed,
            Some(t) if t < MARGIN => break TurnEnd::Late,
            _ => {}
        }
        if !reply.text.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text += reply.text.trim();
        }
        match reply.stop {
            Stop::MaxTokens => break TurnEnd::CutOff,
            Stop::Refusal => break TurnEnd::Declined,
            Stop::End => break TurnEnd::Done,
            Stop::ToolUse => {}
        }
        // Every call gets an answer, or the provider rejects the next round;
        // calls beyond the limit are answered but not run.
        let results = reply
            .calls
            .iter()
            .map(|call| {
                calls += 1;
                if calls > limits.calls {
                    stage.refused += 1;
                    crate::llm::chat::ToolResult {
                        call_id: call.id.clone(),
                        ok: false,
                        content:
                            "{\"ok\":false,\"reason\":\"this turn has used all its tool calls\"}"
                                .into(),
                    }
                } else if call.name == "listen" {
                    progress.listening.store(true, Ordering::Relaxed);
                    let result = run_tool(&mut stage, world, call);
                    progress.listening.store(false, Ordering::Relaxed);
                    result
                } else {
                    let before = stage.cmds.len();
                    let result = run_tool(&mut stage, world, call);
                    if result.ok
                        && stage.cmds.len() != before
                        && let Some(scene) = &target
                    {
                        progress.preview(&stage, &original_tracks, scene);
                    }
                    result
                }
            })
            .collect();
        items.push(Item::Assistant(reply.raw));
        items.push(Item::Results(results));
        if calls >= limits.calls {
            break TurnEnd::OutOfRounds;
        }
    };
    let keep = matches!(end, TurnEnd::Done | TurnEnd::OutOfRounds | TurnEnd::Late);
    // A turn can install an instrument and keep its sound. Only its final
    // installation can be resolved on commit. Older or replaced sources keep
    // their identity so a later same-key install cannot satisfy the save.
    for effect in &mut stage.effects {
        if let Effect::Dismiss(dismissal) = effect {
            dismissal.staged_assignments(&original_tracks, &stage.session.project);
        }
        if let Effect::SaveSound {
            track, instance, ..
        } = effect
            && let Some(final_instrument) = stage.session.project.instrument(*track)
            && instance.as_ref() == Some(&final_instrument.instance())
            && !original_tracks.iter().any(|t| {
                t.id == *track
                    && t.instrument
                        .as_ref()
                        .is_some_and(|i| i.instance() == final_instrument.instance())
            })
        {
            *instance = None;
        }
    }
    Turn {
        cmds: if keep { stage.cmds } else { Vec::new() },
        created: if keep { stage.created } else { Vec::new() },
        effects: if keep { stage.effects } else { Vec::new() },
        text,
        refused: stage.refused,
        rounds,
        end,
    }
}
