//! A stand-in model: scripted for tests, keyword-driven for `--mock` and for
//! running without an API key.  It makes no network call and costs nothing,
//! but goes through the same turn loop, tools and conductor as a real model.

use std::collections::VecDeque;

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
