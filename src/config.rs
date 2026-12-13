// ─── config.rs ────────────────────────────────────────────────────────────────
// User-editable config loaded from `config.json` at the project root.
// Embedded defaults compile in so the binary works without the file.
//
// It holds the cloud LLM setup: which providers exist (name, wire format,
// base URL, name of the key variable), which models are offered and what
// they cost, which model each agent role uses, the session's spending
// limit and jam timing. A model id is `<provider>:<model>`. See `secrets.rs`
// for API keys.

use serde::Deserialize;
use std::sync::OnceLock;

static CONFIG: OnceLock<Config> = OnceLock::new();

const DEFAULT_JSON: &str = include_str!("../config.json");

/// Wire format a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// `POST {base_url}/responses`, `Authorization: Bearer`.
    Openai,
    /// `POST {base_url}/messages`, `x-api-key`.
    Anthropic,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProviderCfg {
    pub name: String,
    pub kind: ProviderKind,
    /// Includes the version prefix, no trailing slash (`https://api.openai.com/v1`).
    pub base_url: String,
    /// Name of the environment / `.env` variable holding the API key.
    pub key_env: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelCfg {
    /// `<provider>:<model>`.
    pub id: String,
    /// Model-specific request fields, deep-merged into the request body
    /// (a `null` value deletes a key).  Keeps per-model knowledge out of code.
    #[serde(default)]
    pub extra: serde_json::Value,
    /// What the provider charges; without it the model's calls count as free
    /// and the spending limit cannot see them.
    #[serde(default)]
    pub price: Option<Price>,
}

/// US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
}

/// Which model each kind of agent uses.  An id that is not usable (no key,
/// not configured) falls back to the first usable model.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Roles {
    /// Plans, builds the rig and arranges: judgement matters.
    #[serde(default)]
    pub producer: String,
    /// Makes many small, bounded edits: speed and price matter.
    #[serde(default)]
    pub player: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub providers: Vec<ProviderCfg>,
    /// Offered models, in order of preference (first usable one is the default).
    #[serde(default)]
    pub models: Vec<ModelCfg>,
    #[serde(default)]
    pub roles: Roles,
    /// What one session may spend on cloud calls, in US dollars; 0 = no limit.
    #[serde(default)]
    pub budget_usd: f64,
    /// Minimum planning time per jam section. Heat still sets its length in bars.
    #[serde(default)]
    pub jam_min_section_seconds: u16,
    /// Speech model, `<provider>:<model>` on a provider with a Realtime endpoint.
    #[serde(default)]
    pub tts_model: String,
    /// Voices speech may use.
    #[serde(default)]
    pub tts_voices: Vec<String>,
    /// Session instructions for the speech model (how to read a line).
    #[serde(default)]
    pub tts_instructions: String,
    /// What a spoken response costs, in dollars per million of its tokens.
    #[serde(default)]
    pub tts_price: f64,
    /// Transcription model, `<provider>:<model>`.
    #[serde(default)]
    pub stt_model: String,
    /// What a minute of transcribed audio costs, in dollars.
    #[serde(default)]
    pub stt_price_per_minute: f64,
}

pub fn get() -> &'static Config {
    CONFIG.get_or_init(|| parse_config(std::fs::read_to_string("config.json").ok().as_deref()))
}

/// Build the config from an optional user file.  The file's top-level keys
/// are overlaid on the embedded defaults, so a `config.json` written before
/// providers existed still gets the default providers and models.  Pure.
pub fn parse_config(file_json: Option<&str>) -> Config {
    let defaults: serde_json::Value =
        serde_json::from_str(DEFAULT_JSON).expect("embedded config.json is valid");
    let mut merged = defaults.clone();
    match file_json.map(serde_json::from_str::<serde_json::Value>) {
        Some(Ok(serde_json::Value::Object(file))) => {
            for (key, value) in file {
                // A mistyped section length must not reset the user's spending limit.
                if key == "jam_min_section_seconds" && u16::deserialize(&value).is_err() {
                    log::warn!("jam_min_section_seconds must be a whole number from 0 to 65535");
                    continue;
                }
                merged[key] = value;
            }
        }
        Some(_) => log::warn!("config.json is not a JSON object - using embedded defaults"),
        None => {}
    }
    serde_json::from_value(merged).unwrap_or_else(|e| {
        log::warn!("config.json parse error: {e} - using embedded defaults");
        serde_json::from_value(defaults).expect("embedded config.json is valid")
    })
}

/// Split a model id into its configured provider and the provider's model
/// name.  `None` for an unknown provider, a missing `:` or an empty model
/// (so legacy GGUF paths never resolve).  Pure.
pub fn provider_for<'c, 'i>(cfg: &'c Config, id: &'i str) -> Option<(&'c ProviderCfg, &'i str)> {
    let (provider, model) = id.split_once(':')?;
    let provider = cfg.providers.iter().find(|p| p.name == provider)?;
    (!model.is_empty()).then_some((provider, model))
}

/// Configured model ids whose provider key is available, in config order.  Pure.
pub fn usable_models(cfg: &Config, has_key: impl Fn(&str) -> bool) -> Vec<String> {
    cfg.models
        .iter()
        .filter(|m| provider_for(cfg, &m.id).is_some_and(|(p, _)| has_key(&p.key_env)))
        .map(|m| m.id.clone())
        .collect()
}

/// Model to use for a stored id: the id itself when it names a configured
/// provider, otherwise (legacy GGUF path, empty) the first usable model, or
/// the first configured one when no key is present.  Pure.
pub fn resolve_model(cfg: &Config, stored: &str, usable: &[String]) -> String {
    if provider_for(cfg, stored).is_some() {
        return stored.to_string();
    }
    usable
        .first()
        .cloned()
        .or_else(|| cfg.models.first().map(|m| m.id.clone()))
        .unwrap_or_default()
}

/// Trust boundary for model ids chosen by an LLM or an API caller: only an
/// exact usable id passes, anything else means "inherit the global model".  Pure.
pub fn allowed_model(usable: &[String], requested: Option<&str>) -> Option<String> {
    requested
        .filter(|r| usable.iter().any(|u| u == r))
        .map(str::to_string)
}

/// The model a role uses: its configured id when that names a configured
/// provider, otherwise the first usable model.  Pure.
pub fn role_model(cfg: &Config, role: &str, usable: &[String]) -> String {
    resolve_model(cfg, role, usable)
}

/// The configured price of a model, if any.  Pure.
pub fn price_of(cfg: &Config, id: &str) -> Option<Price> {
    cfg.models.iter().find(|m| m.id == id).and_then(|m| m.price)
}

/// Display name of a model id: the part after the provider prefix.  Pure.
pub fn model_short(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, model)| model)
}

/// Usable model ids for the pickers and the API (reads env / `.env`).
pub fn selectable_models() -> Vec<String> {
    usable_models(get(), |key| crate::secrets::get(key).is_some())
}
