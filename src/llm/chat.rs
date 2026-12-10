//! A tool-calling conversation with a model, in both wire formats.
//!
//! An agent turn is a short loop: send the conversation and the tools, get
//! back text and tool calls, run the calls, send their results, repeat.
//! [`ChatBackend::round`] is one such round trip; everything else here is
//! pure and turns a [`Request`] into a provider's body and its reply back
//! into a [`Reply`].
//!
//! - OpenAI: the Responses API, stateless (`store: false`).  The reply's
//!   output items, reasoning included, are replayed verbatim on the next
//!   round, followed by one `function_call_output` per call.  Tools are
//!   strict: the schema subset is produced by [`tool_schema::strictify`].
//! - Anthropic: the Messages API.  The assistant's content blocks are
//!   replayed verbatim, followed by one user message of `tool_result`
//!   blocks.  Tools are not strict: arguments are validated when the
//!   command is parsed, and a bad one comes back to the model as an error.

use serde_json::{Value, json};

use crate::config::ProviderKind;
use crate::llm::backend::{BackendError, Usage, merge_extra};
use crate::llm::tool_schema;

/// A tool the model may call.  `parameters` is a JSON Schema object.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// One call the model made.  `args` is `Null` when its arguments were not
/// valid JSON: the tool then answers with an error instead of running.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub ok: bool,
    pub content: String,
}

/// One entry of the conversation, oldest first.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    User(String),
    /// What the model answered, as the provider sent it ([`Reply::raw`]):
    /// replayed untouched so reasoning and call ids stay valid.
    Assistant(Value),
    /// The results of every call in the assistant entry before it.
    Results(Vec<ToolResult>),
}

pub struct Request<'a> {
    pub system: &'a str,
    pub tools: &'a [ToolDef],
    pub items: &'a [Item],
    pub max_output_tokens: u32,
}

/// Why the model stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It is done; `text` is its answer.
    End,
    /// It wants the results of `calls`.
    ToolUse,
    /// The output limit cut it off: its calls may be incomplete.
    MaxTokens,
    /// It declined.
    Refusal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub stop: Stop,
    /// The provider's own form of this answer, for [`Item::Assistant`].
    pub raw: Value,
}

/// One round trip to a model.  Implemented by the HTTP backend and by the
/// scripted one tests and `--mock` use.
pub trait ChatBackend {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError>;
}

/// The request body for one round.  `extra` is the model's own request
/// fields from `config.json`, merged last.
pub fn build_body(kind: ProviderKind, model: &str, request: &Request<'_>, extra: &Value) -> Value {
    let mut body = match kind {
        ProviderKind::Openai => openai_body(model, request),
        ProviderKind::Anthropic => anthropic_body(model, request),
    };
    merge_extra(&mut body, extra);
    body
}

fn openai_body(model: &str, request: &Request<'_>) -> Value {
    let mut input = Vec::new();
    for item in request.items {
        match item {
            Item::User(text) => input.push(json!({ "role": "user", "content": text })),
            Item::Assistant(raw) => input.extend(raw.as_array().into_iter().flatten().cloned()),
            Item::Results(results) => input.extend(results.iter().map(|r| {
                json!({ "type": "function_call_output", "call_id": r.call_id, "output": r.content })
            })),
        }
    }
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|t| tool_schema::tool_def(&t.name, &t.description, t.parameters.clone()))
        .collect();
    json!({
        "model": model,
        "instructions": request.system,
        "input": input,
        "tools": tools,
        "max_output_tokens": request.max_output_tokens,
        // Nothing is kept at the provider; reasoning comes back encrypted
        // and is replayed with the rest of the output.
        "store": false,
        "include": ["reasoning.encrypted_content"],
    })
}

fn anthropic_body(model: &str, request: &Request<'_>) -> Value {
    let messages: Vec<Value> = request
        .items
        .iter()
        .map(|item| match item {
            Item::User(text) => json!({ "role": "user", "content": text }),
            Item::Assistant(raw) => json!({ "role": "assistant", "content": raw }),
            Item::Results(results) => {
                let blocks: Vec<Value> = results
                    .iter()
                    .map(|r| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": r.call_id,
                            "content": r.content,
                            "is_error": !r.ok,
                        })
                    })
                    .collect();
                json!({ "role": "user", "content": blocks })
            }
        })
        .collect();
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.parameters }))
        .collect();
    json!({
        "model": model,
        "max_tokens": request.max_output_tokens,
        // Tools and system prompt are the same on every round of a turn and
        // across turns: one cache breakpoint after them.
        "system": [{ "type": "text", "text": request.system, "cache_control": { "type": "ephemeral" } }],
        "tools": tools,
        "messages": messages,
    })
}

/// Read one reply.  The usage is returned even when the reply is an error,
/// because it was billed.
pub fn parse_reply(kind: ProviderKind, reply: &Value) -> (Usage, Reply) {
    match kind {
        ProviderKind::Openai => openai_reply(reply),
        ProviderKind::Anthropic => anthropic_reply(reply),
    }
}

fn openai_reply(reply: &Value) -> (Usage, Reply) {
    let usage = Usage {
        input: reply["usage"]["input_tokens"].as_u64().unwrap_or(0),
        output: reply["usage"]["output_tokens"].as_u64().unwrap_or(0),
    };
    let (mut text, mut calls, mut refused) = (String::new(), Vec::new(), false);
    for item in reply["output"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("output_text") => text += part["text"].as_str().unwrap_or(""),
                        Some("refusal") => refused = true,
                        _ => {}
                    }
                }
            }
            Some("function_call") => calls.push(ToolCall {
                id: item["call_id"].as_str().unwrap_or("").to_string(),
                name: item["name"].as_str().unwrap_or("").to_string(),
                // Arguments arrive as a JSON string.
                args: item["arguments"]
                    .as_str()
                    .and_then(|a| serde_json::from_str(a).ok())
                    .unwrap_or(Value::Null),
            }),
            _ => {}
        }
    }
    let cut_off = reply["status"] == "incomplete";
    let stop = match () {
        _ if refused => Stop::Refusal,
        _ if cut_off => Stop::MaxTokens,
        _ if !calls.is_empty() => Stop::ToolUse,
        _ => Stop::End,
    };
    let raw = reply["output"].clone();
    (
        usage,
        Reply {
            text,
            calls,
            stop,
            raw,
        },
    )
}

fn anthropic_reply(reply: &Value) -> (Usage, Reply) {
    let u = &reply["usage"];
    let count = |key: &str| u[key].as_u64().unwrap_or(0);
    let usage = Usage {
        // Cached parts of the prompt are reported separately from the rest.
        input: count("input_tokens")
            + count("cache_creation_input_tokens")
            + count("cache_read_input_tokens"),
        output: count("output_tokens"),
    };
    let (mut text, mut calls) = (String::new(), Vec::new());
    for block in reply["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => text += block["text"].as_str().unwrap_or(""),
            Some("tool_use") => calls.push(ToolCall {
                id: block["id"].as_str().unwrap_or("").to_string(),
                name: block["name"].as_str().unwrap_or("").to_string(),
                args: block["input"].clone(),
            }),
            _ => {}
        }
    }
    let stop = match reply["stop_reason"].as_str() {
        Some("refusal") => Stop::Refusal,
        Some("max_tokens") => Stop::MaxTokens,
        Some("tool_use") => Stop::ToolUse,
        _ if !calls.is_empty() => Stop::ToolUse,
        _ => Stop::End,
    };
    let raw = reply["content"].clone();
    (
        usage,
        Reply {
            text,
            calls,
            stop,
            raw,
        },
    )
}
