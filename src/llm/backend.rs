// ─── llm/backend.rs ───────────────────────────────────────────────────────────
// HTTPS inference backend for cloud models.
//
// One `HttpBackend` serves one pipeline turn for one model.  It implements
// the pipeline's `PipelineBackend` trait over two wire formats:
//
//   • `openai`    — POST {base}/chat/completions, `Authorization: Bearer`
//   • `anthropic` — POST {base}/messages, `x-api-key`
//
// The lane's JSON Schema is embedded in the system prompt (the lane schemas
// use features neither provider's strict mode accepts); the reply is parsed
// with the same `split_thinking` → `repair_json` chain as before.
//
// No sampling parameters are sent (current models reject them) and nothing
// model-specific lives in code: each configured model may carry an `extra`
// JSON object that is deep-merged into the request body.
//
// Everything except `HttpBackend::post` is pure and unit-tested in
// `tests/backend_tests.rs`.

use crate::config::{Config, ProviderKind};
use crate::llm::json_repair::{repair_json, split_thinking};
use serde_json::{Value, json};
use std::time::Duration;

/// Tokens billed for one or more calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

impl Usage {
    pub fn total(self) -> u64 {
        self.input + self.output
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackendError {
    /// Model id has no configured `<provider>:` prefix.
    UnknownModel(String),
    /// The provider's key variable is not set (carries the variable name).
    MissingKey(String),
    /// Session token budget is used up.
    BudgetExhausted,
    /// Key rejected, no credit or unknown model — retrying cannot help.
    Auth(u16, String),
    /// 429 with the provider's `retry-after` seconds, if any.
    RateLimited(Option<u64>),
    /// Network failure or 5xx.
    Transient(String),
    Http(u16, String),
    /// The model declined the request.
    Refusal,
    /// Output hit the token limit before the JSON was complete.
    MaxTokens,
    Empty,
    NonJson(String),
}

impl BackendError {
    /// Only a garbled or empty reply is worth a second paid call.  Provider
    /// and account errors latch the backend; a refusal or a truncated reply
    /// would be billed again for the same outcome.
    pub fn worth_retry(&self) -> bool {
        matches!(self, Self::Empty | Self::NonJson(_))
    }
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownModel(id) => {
                write!(f, "unknown model '{id}' (expected <provider>:<model>)")
            }
            Self::MissingKey(var) => write!(f, "{var} is not set (environment or .env)"),
            Self::BudgetExhausted => write!(
                f,
                "session token budget reached (token_budget in config.json)"
            ),
            Self::Auth(code, msg) => write!(f, "provider rejected the request ({code}): {msg}"),
            Self::RateLimited(_) => write!(f, "rate limited by the provider"),
            Self::Transient(msg) => write!(f, "provider unreachable: {msg}"),
            Self::Http(code, msg) => write!(f, "provider error {code}: {msg}"),
            Self::Refusal => write!(f, "the model declined the request"),
            Self::MaxTokens => write!(f, "reply hit the output token limit"),
            Self::Empty => write!(f, "reply contained no text"),
            Self::NonJson(text) => write!(f, "reply was not a JSON object: {text}"),
        }
    }
}

impl std::error::Error for BackendError {}

// ── Pure request / reply helpers ──────────────────────────────────────────────

pub fn endpoint(kind: ProviderKind, base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    match kind {
        ProviderKind::Openai => format!("{base}/chat/completions"),
        ProviderKind::Anthropic => format!("{base}/messages"),
    }
}

/// Append the lane schema to the system prompt.
pub fn with_schema(system: &str, schema: &Value) -> String {
    format!(
        "{system}\n\nOUTPUT SCHEMA (JSON Schema). Reply with exactly one JSON object that \
         validates against it; no code fences, no prose:\n{schema}"
    )
}

/// Deep-merge `extra` into `base`; a `null` in `extra` deletes the key.
pub fn merge_extra(base: &mut Value, extra: &Value) {
    let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) else {
        return;
    };
    for (key, value) in extra {
        match base.get_mut(key) {
            _ if value.is_null() => {
                base.remove(key);
            }
            Some(existing) if existing.is_object() && value.is_object() => {
                merge_extra(existing, value)
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

pub fn build_body(
    kind: ProviderKind,
    model: &str,
    system: &str,
    user: &str,
    schema: &Value,
    extra: &Value,
) -> Value {
    let system = with_schema(system, schema);
    let mut body = match kind {
        ProviderKind::Openai => json!({
            "model": model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ],
        }),
        // max_tokens is required by the Messages API; it is a ceiling that
        // also covers thinking tokens, not a target.
        ProviderKind::Anthropic => json!({
            "model": model,
            "max_tokens": 16000,
            "system": system,
            "messages": [{ "role": "user", "content": user }],
        }),
    };
    merge_extra(&mut body, extra);
    body
}

/// Extract usage and reply text.  Usage is returned even when the reply is
/// an error, because a truncated or refused reply is still billed.
pub fn parse_reply(kind: ProviderKind, reply: &Value) -> (Usage, Result<String, BackendError>) {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let (usage, stop, text) = match kind {
        ProviderKind::Openai => {
            let u = &reply["usage"];
            let choice = &reply["choices"][0];
            let stop = match choice["finish_reason"].as_str() {
                Some("length") => Some(BackendError::MaxTokens),
                Some("content_filter") => Some(BackendError::Refusal),
                _ if choice["message"]["refusal"].is_string() => Some(BackendError::Refusal),
                _ => None,
            };
            let text = choice["message"]["content"]
                .as_str()
                .unwrap_or("")
                .to_string();
            (
                Usage {
                    input: n(&u["prompt_tokens"]),
                    output: n(&u["completion_tokens"]),
                },
                stop,
                text,
            )
        }
        ProviderKind::Anthropic => {
            let u = &reply["usage"];
            let stop = match reply["stop_reason"].as_str() {
                Some("refusal") => Some(BackendError::Refusal),
                Some("max_tokens") => Some(BackendError::MaxTokens),
                _ => None,
            };
            // Thinking blocks may precede the text block: never index content[0].
            let text = reply["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect::<String>();
            (
                Usage {
                    input: n(&u["input_tokens"])
                        + n(&u["cache_creation_input_tokens"])
                        + n(&u["cache_read_input_tokens"]),
                    output: n(&u["output_tokens"]),
                },
                stop,
                text,
            )
        }
    };
    let result = match stop {
        Some(err) => Err(err),
        None if text.trim().is_empty() => Err(BackendError::Empty),
        None => Ok(text),
    };
    (usage, result)
}

/// Map a non-2xx status to an error.  `retry_after` is the header in seconds.
pub fn classify_status(code: u16, retry_after: Option<u64>, body: &str) -> BackendError {
    // One line, bounded: provider error bodies are pretty-printed JSON.
    let msg: String = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    // A 429 that means "out of credit" will not clear by waiting.
    let no_credit =
        body.contains("insufficient_quota") || body.contains("enforced_spend_limit_reached");
    match code {
        401..=404 => BackendError::Auth(code, msg),
        429 if no_credit => BackendError::Auth(code, msg),
        429 => BackendError::RateLimited(retry_after),
        500..=599 => BackendError::Transient(format!("status {code}")),
        _ => BackendError::Http(code, msg),
    }
}

/// How long to wait before the single in-call retry; `None` = do not retry.
pub fn retry_delay_ms(err: &BackendError) -> Option<u64> {
    match err {
        BackendError::RateLimited(after) => Some(after.unwrap_or(2).min(20) * 1000),
        BackendError::Transient(_) => Some(2000),
        _ => None,
    }
}

/// Tokens left in the session budget; `None` = unlimited (`budget == 0`).
pub fn budget_left(budget: u64, spent: u64) -> Option<u64> {
    (budget > 0).then(|| budget.saturating_sub(spent))
}

// ── Session spend ─────────────────────────────────────────────────────────────

/// Tokens billed this session by inference and speech.  Process-wide and
/// outside `AppState` on purpose: state is rolled back by undo, reset and
/// project load, and none of those may refill the budget.
static SESSION_TOKENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn session_tokens() -> u64 {
    SESSION_TOKENS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn add_session_tokens(tokens: u64) {
    SESSION_TOKENS.fetch_add(tokens, std::sync::atomic::Ordering::Relaxed);
}

// ── Backend ───────────────────────────────────────────────────────────────────

/// Holds the API key, so deliberately not `Debug`.
pub struct HttpBackend {
    kind: ProviderKind,
    url: String,
    key: String,
    model: String,
    extra: Value,
    budget_left: Option<u64>,
    /// Tokens billed by this backend so far.
    pub usage: Usage,
    /// Set by the first fatal error; later calls return it without a request.
    pub fatal: Option<BackendError>,
}

impl HttpBackend {
    pub fn for_model(
        id: &str,
        cfg: &Config,
        budget_left: Option<u64>,
    ) -> Result<Self, BackendError> {
        let (provider, model) = crate::config::provider_for(cfg, id)
            .ok_or_else(|| BackendError::UnknownModel(id.to_string()))?;
        let key = crate::secrets::get(&provider.key_env)
            .ok_or_else(|| BackendError::MissingKey(provider.key_env.clone()))?;
        Ok(Self {
            kind: provider.kind,
            url: endpoint(provider.kind, &provider.base_url),
            key,
            model: model.to_string(),
            extra: cfg
                .models
                .iter()
                .find(|m| m.id == id)
                .map_or(Value::Null, |m| m.extra.clone()),
            budget_left,
            usage: Usage::default(),
            fatal: None,
        })
    }

    fn post(&self, body: &Value) -> Result<Value, BackendError> {
        // One client for the whole process: its connection pool keeps the
        // TLS session to the provider open between lanes and turns.
        static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
        let agent = AGENT.get_or_init(|| {
            ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_global(Some(Duration::from_secs(120)))
                .http_status_as_error(false)
                .build()
                .into()
        });
        let request = agent.post(&self.url);
        let request = match self.kind {
            ProviderKind::Openai => request.header("authorization", format!("Bearer {}", self.key)),
            ProviderKind::Anthropic => request
                .header("x-api-key", &self.key)
                .header("anthropic-version", "2026-10-21"),
        };
        let resp = request
            .send_json(body)
            .map_err(|e| BackendError::Transient(e.to_string()))?;
        let code = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let text = resp
            .into_body()
            .read_to_string()
            .map_err(|e| BackendError::Transient(e.to_string()))?;
        if !(200..300).contains(&code) {
            return Err(classify_status(code, retry_after, &text));
        }
        serde_json::from_str(&text)
            .map_err(|e| BackendError::Transient(format!("unreadable response body: {e}")))
    }
}

impl HttpBackend {
    /// One call that must answer with a JSON object matching `schema`.
    /// Garbled replies are repaired where possible; provider errors latch.
    pub fn infer_json(
        &mut self,
        system: &str,
        user: &str,
        schema: &Value,
    ) -> Result<Value, BackendError> {
        if let Some(err) = &self.fatal {
            return Err(err.clone());
        }
        if self
            .budget_left
            .is_some_and(|left| self.usage.total() >= left)
        {
            self.fatal = Some(BackendError::BudgetExhausted);
            return Err(BackendError::BudgetExhausted);
        }
        let body = build_body(self.kind, &self.model, system, user, schema, &self.extra);
        let mut result = self.post(&body);
        if let Err(err) = &result
            && let Some(ms) = retry_delay_ms(err)
        {
            log::warn!("LLM: {err} - retrying once in {ms} ms");
            std::thread::sleep(Duration::from_millis(ms));
            result = self.post(&body);
        }
        let reply = result.inspect_err(|err| self.fatal = Some(err.clone()))?;
        let (usage, text) = parse_reply(self.kind, &reply);
        self.usage.input += usage.input;
        self.usage.output += usage.output;
        let text = text?;
        let (_thinking, json_text) = split_thinking(&text);
        repair_json(json_text.trim())
            .filter(Value::is_object)
            .ok_or_else(|| BackendError::NonJson(json_text.chars().take(160).collect()))
    }
}
