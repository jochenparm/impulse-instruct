//! One agent turn: a bounded loop of model rounds and tool calls.
//!
//! The turn works on a private copy of the session and ends with a list of
//! commands that copy accepted.  Whoever ran the turn sends them to the
//! conductor as one transaction, so a turn is one undo step and lands
//! together.  A turn that was cut off, declined, cancelled or lost its
//! backend hands back no commands: half a change is worse than none.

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

/// Whether the line of `bar` is less than [`MARGIN`] after `now` (or has
/// passed) by the clock that runs. Never while the transport is stopped.
pub fn near_bar(anchor: Option<Anchor>, now: Instant, bar: u32, bar_ticks: u32) -> bool {
    anchor
        .filter(|a| a.rate > 0.0)
        .is_some_and(|a| a.tick_at(now + MARGIN) >= f64::from(bar) * f64::from(bar_ticks))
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
/// starting from `message`. `late` says when the bar line the turn works
/// towards has come too near for another round.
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
    late: &dyn Fn() -> bool,
) -> Turn {
    let mut items = vec![Item::User(message)];
    let (mut text, mut calls, mut rounds) = (String::new(), 0u16, 0u8);
    let end = loop {
        if cancel.load(Ordering::Relaxed) {
            break TurnEnd::Cancelled;
        }
        if late() {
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
        let reply = match backend.round(&request) {
            Ok(reply) => reply,
            Err(err) => break TurnEnd::Failed(err),
        };
        // What it staged would now land after its bar line.
        if late() {
            break TurnEnd::Late;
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
                } else {
                    run_tool(&mut stage, world, call)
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
