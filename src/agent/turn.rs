//! One agent turn: a bounded loop of model rounds and tool calls.
//!
//! The turn works on a private copy of the session and ends with a list of
//! commands that copy accepted.  Whoever ran the turn sends them to the
//! conductor as one transaction, so a turn is one undo step and lands
//! together.  A turn that was cut off, declined, cancelled or lost its
//! backend hands back no commands: half a change is worse than none.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::agent::tools::{Effect, Stage, World, run_tool};
use crate::command::{Command, Created};
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Item, Request, Stop, ToolDef};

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
    /// The output limit cut an answer off.
    CutOff,
    /// The model declined.
    Declined,
    Cancelled,
    Failed(BackendError),
}

pub struct Turn {
    /// The turn's transaction, empty unless it ended `Done` or `OutOfRounds`.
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
/// starting from `message`.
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
) -> Turn {
    let mut items = vec![Item::User(message)];
    let (mut text, mut calls, mut rounds) = (String::new(), 0u16, 0u8);
    let end = loop {
        if cancel.load(Ordering::Relaxed) {
            break TurnEnd::Cancelled;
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
    let keep = matches!(end, TurnEnd::Done | TurnEnd::OutOfRounds);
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
