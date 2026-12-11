//! A stand-in model: scripted for tests, keyword-driven for `--mock` and for
//! running without an API key, or answering from a file with
//! `--mock-script` ([`Script`]).  It makes no network call and costs
//! nothing, but goes through the same turn loop, tools and conductor as a
//! real model.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent::context::REQUEST;
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Item, Reply, Request, Stop, ToolCall};

#[derive(Default)]
pub struct MockBackend {
    /// Replies to give in order; once empty, [`keyword_reply`] answers.
    pub script: VecDeque<Result<Reply, BackendError>>,
    /// The conversation as it was sent on each round.
    pub seen: Vec<Vec<Item>>,
}

impl MockBackend {
    pub fn scripted(replies: impl IntoIterator<Item = Result<Reply, BackendError>>) -> MockBackend {
        MockBackend {
            script: replies.into_iter().collect(),
            seen: Vec::new(),
        }
    }
}

impl ChatBackend for MockBackend {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        self.seen.push(request.items.to_vec());
        self.script
            .pop_front()
            .unwrap_or_else(|| Ok(keyword_reply(request.items)))
    }
}

/// A reply that calls `calls` (name, arguments).
pub fn calls(calls: &[(&str, Value)]) -> Reply {
    Reply {
        text: String::new(),
        calls: calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| ToolCall {
                id: format!("call_{i}"),
                name: (*name).to_string(),
                args: args.clone(),
            })
            .collect(),
        stop: Stop::ToolUse,
        raw: Value::Null,
    }
}

/// A reply that ends the turn with `text`.
pub fn says(text: &str) -> Reply {
    Reply {
        text: text.into(),
        calls: Vec::new(),
        stop: Stop::End,
        raw: Value::Null,
    }
}

/// A scripted reply and how long the stand-in takes to give it, as a model
/// would take to answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Scripted {
    pub reply: Reply,
    pub delay: Duration,
}

impl From<Reply> for Scripted {
    fn from(reply: Reply) -> Self {
        Scripted {
            reply,
            delay: Duration::ZERO,
        }
    }
}

/// What every agent answers with `--mock-script <file>`, and what the user
/// said aloud.  The file:
///
/// ```json
/// {
///   "producer": [
///     { "calls": [["set_tempo", { "bpm": 97 }], ["say", { "text": "97 it is." }]], "delay_ms": 3000 },
///     { "text": "Done." }
///   ],
///   "player": [],
///   "heard": ["set the tempo to 97"]
/// }
/// ```
///
/// A reply with `calls` (tool name and arguments) has them run and is
/// followed by the next reply; one without ends the turn with its `text`.
/// A reply with `delay_ms` is given that many milliseconds after it is asked
/// for, as a slow model would answer, so a running turn can be watched or
/// cancelled (the log says "script: the next reply comes in N ms" as it
/// starts waiting); without it, at once.  Every Producer turn (a prompt or a jam
/// plan) takes the next `producer` replies, every player's turn the next
/// `player` ones.  Once a list is used up, a turn ends at once, saying how
/// many of its last calls were refused.  Each clip the user speaks is heard
/// as the next of `heard`, unless it is silent.  All fields are optional.
#[derive(Debug, Default)]
pub struct Script {
    pub producer: Vec<Scripted>,
    pub player: Vec<Scripted>,
    pub heard: Vec<String>,
}

impl Script {
    /// The script in `json`, or why it is none.
    pub fn parse(json: &str) -> Result<Script, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Step {
            #[serde(default)]
            text: String,
            #[serde(default)]
            calls: Vec<(String, Value)>,
            #[serde(default)]
            delay_ms: u64,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            #[serde(default)]
            producer: Vec<Step>,
            #[serde(default)]
            player: Vec<Step>,
            #[serde(default)]
            heard: Vec<String>,
        }
        let file: File =
            serde_json::from_str(json).map_err(|e| format!("not a stand-in script: {e}"))?;
        let reply = |step: Step| {
            let named: Vec<(&str, Value)> = step
                .calls
                .iter()
                .map(|(name, args)| (name.as_str(), args.clone()))
                .collect();
            let reply = if named.is_empty() {
                says("")
            } else {
                calls(&named)
            };
            Scripted {
                reply: Reply {
                    text: step.text,
                    ..reply
                },
                delay: Duration::from_millis(step.delay_ms),
            }
        };
        Ok(Script {
            producer: file.producer.into_iter().map(reply).collect(),
            player: file.player.into_iter().map(reply).collect(),
            heard: file.heard,
        })
    }

    /// The script in the file at `path`.
    pub fn load(path: &str) -> Result<Script, String> {
        let json = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        Script::parse(&json).map_err(|e| format!("{path}: {e}"))
    }
}

/// A turn's model on a list of scripted replies it shares with the other
/// turns of its role.
pub struct ScriptBackend(pub Arc<Mutex<VecDeque<Scripted>>>);

impl ChatBackend for ScriptBackend {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        let next = self.0.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        Ok(match next {
            Some(Scripted { reply, delay }) => {
                if !delay.is_zero() {
                    // A scenario waits for this line to act while the reply is on its way.
                    log::info!("script: the next reply comes in {} ms", delay.as_millis());
                }
                std::thread::sleep(delay);
                reply
            }
            None => match request.items.last() {
                Some(Item::Results(_)) => keyword_reply(request.items),
                _ => says("(script) The script has no reply left."),
            },
        })
    }
}

/// The first number in `text` that follows the word `after`.
fn number_after(text: &str, after: &str) -> Option<f64> {
    let rest = &text[text.find(after)? + after.len()..];
    rest.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|word| !word.is_empty())?
        .parse()
        .ok()
}

/// What the mock does with a request: it understands a tempo, "play" and
/// "stop", and says so plainly for anything else.
pub fn keyword_reply(items: &[Item]) -> Reply {
    match items.last() {
        Some(Item::Results(results)) => {
            let refused = results.iter().filter(|r| !r.ok).count();
            if refused > 0 {
                says(&format!("(mock) {refused} of my changes were refused."))
            } else {
                says("(mock) Done.")
            }
        }
        Some(Item::User(message)) => {
            let asked = message
                .rsplit_once(REQUEST)
                .map_or(message.as_str(), |(_, asked)| asked)
                .to_lowercase();
            let mut wanted = Vec::new();
            if let Some(bpm) = number_after(&asked, "tempo").or_else(|| number_after(&asked, "bpm"))
            {
                wanted.push(("set_tempo", json!({ "bpm": bpm })));
            }
            if asked.contains("stop") {
                wanted.push(("stop", json!({})));
            } else if asked.contains("play") {
                wanted.push(("play", json!({})));
            }
            if wanted.is_empty() {
                says(
                    "(mock) No model is in use, so I only understand a tempo, play and stop. \
                     Set an API key to talk to a real Producer.",
                )
            } else {
                calls(&wanted)
            }
        }
        _ => says("(mock) Nothing to do."),
    }
}
