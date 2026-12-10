//! The HTTPS side of a model conversation, and what it costs.
//!
//! One [`HttpBackend`] serves one agent turn on one model.  It sends each
//! round of the conversation ([`crate::llm::chat`]) to the provider, counts
//! what the reply cost against the session's spending limit, and stops for
//! good on the first error that a retry cannot cure.
//!
//! Nothing model-specific lives in code: each configured model may carry an
//! `extra` JSON object that is deep-merged into the request body, and its
//! price.  Everything except `HttpBackend::post` is pure.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::config::{Config, Price, ProviderKind};
use crate::llm::chat::{ChatBackend, Reply, Request, build_body, parse_reply};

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

    /// What these tokens cost, in millionths of a dollar.  A price is in
    /// dollars per million tokens, so tokens times price is exactly that.
    /// No price means the cost is unknown and counts as nothing.
    pub fn micro_usd(self, price: Option<Price>) -> u64 {
        price.map_or(0, |p| {
            (self.input as f64 * p.input + self.output as f64 * p.output).round() as u64
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackendError {
    /// Model id has no configured `<provider>:` prefix.
    UnknownModel(String),
    /// The provider's key variable is not set (carries the variable name).
    MissingKey(String),
    /// The session's spending limit is used up.
    BudgetExhausted,
    /// Key rejected, no credit or unknown model: retrying cannot help.
    Auth(u16, String),
    /// 429 with the provider's `retry-after` seconds, if any.
    RateLimited(Option<u64>),
    /// Network failure or 5xx.
    Transient(String),
    Http(u16, String),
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
                "the session's spending limit is reached (budget_usd in config.json)"
            ),
            Self::Auth(code, msg) => write!(f, "provider rejected the request ({code}): {msg}"),
            Self::RateLimited(_) => write!(f, "rate limited by the provider"),
            Self::Transient(msg) => write!(f, "provider unreachable: {msg}"),
            Self::Http(code, msg) => write!(f, "provider error {code}: {msg}"),
        }
    }
}

impl std::error::Error for BackendError {}

// ── Pure helpers ──────────────────────────────────────────────────────────────

pub fn endpoint(kind: ProviderKind, base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    match kind {
        ProviderKind::Openai => format!("{base}/responses"),
        ProviderKind::Anthropic => format!("{base}/messages"),
    }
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

/// Whether a session that has spent `spent_usd` may make another call under
/// a limit of `budget_usd` (0 = no limit).
pub fn within_budget(budget_usd: f64, spent_usd: f64) -> bool {
    budget_usd <= 0.0 || spent_usd < budget_usd
}

// ── Session spend ─────────────────────────────────────────────────────────────

/// What this session's cloud calls have cost, in millionths of a dollar.
/// Process-wide and outside the project on purpose: the project is rolled
/// back by undo and replaced by loading, and neither may refill the budget.
static SESSION_MICRO_USD: AtomicU64 = AtomicU64::new(0);

pub fn session_spent_usd() -> f64 {
    SESSION_MICRO_USD.load(Ordering::Relaxed) as f64 / 1e6
}

pub fn add_session_cost(micro_usd: u64) {
    SESSION_MICRO_USD.fetch_add(micro_usd, Ordering::Relaxed);
}

// ── Backend ───────────────────────────────────────────────────────────────────

/// Holds the API key, so deliberately not `Debug`.
pub struct HttpBackend {
    kind: ProviderKind,
    url: String,
    key: String,
    model: String,
    extra: Value,
    price: Option<Price>,
    budget_usd: f64,
    /// Tokens billed by this backend so far.
    pub usage: Usage,
    /// Set by the first error; later rounds return it without a request.
    pub fatal: Option<BackendError>,
}

impl HttpBackend {
    pub fn for_model(id: &str, cfg: &Config) -> Result<Self, BackendError> {
        let (provider, model) = crate::config::provider_for(cfg, id)
            .ok_or_else(|| BackendError::UnknownModel(id.to_string()))?;
        let key = crate::secrets::get(&provider.key_env)
            .ok_or_else(|| BackendError::MissingKey(provider.key_env.clone()))?;
        let entry = cfg.models.iter().find(|m| m.id == id);
        Ok(Self {
            kind: provider.kind,
            url: endpoint(provider.kind, &provider.base_url),
            key,
            model: model.to_string(),
            extra: entry.map_or(Value::Null, |m| m.extra.clone()),
            price: entry.and_then(|m| m.price),
            budget_usd: cfg.budget_usd,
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

impl ChatBackend for HttpBackend {
    /// One round trip.  A rate limit or a network failure is retried once
    /// after a pause; any error that remains ends this backend's turn.
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        if let Some(err) = &self.fatal {
            return Err(err.clone());
        }
        // Checked before every request: players run at the same time and
        // spend from the same session.
        if !within_budget(self.budget_usd, session_spent_usd()) {
            self.fatal = Some(BackendError::BudgetExhausted);
            return Err(BackendError::BudgetExhausted);
        }
        let body = build_body(self.kind, &self.model, request, &self.extra);
        let mut result = self.post(&body);
        if let Err(err) = &result
            && let Some(ms) = retry_delay_ms(err)
        {
            log::warn!("model: {err}; retrying once in {ms} ms");
            std::thread::sleep(Duration::from_millis(ms));
            result = self.post(&body);
        }
        let reply = result.inspect_err(|err| self.fatal = Some(err.clone()))?;
        let (usage, reply) = parse_reply(self.kind, &reply);
        self.usage.input += usage.input;
        self.usage.output += usage.output;
        add_session_cost(usage.micro_usd(self.price));
        Ok(reply)
    }
}
