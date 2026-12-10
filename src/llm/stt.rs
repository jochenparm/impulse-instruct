//! Speech to text: one recorded clip goes to the provider's transcription
//! endpoint and comes back as words.  Everything but [`transcribe`] is pure.
use std::time::Duration;

use serde_json::Value;

use crate::audio::capture::{Recording, wav};
use crate::llm::backend::{add_session_cost, session_spent_usd, within_budget};

const BOUNDARY: &str = "kapellmeister-clip-7d1c0f";

/// The body of a transcription request: the model, and the clip as a WAV
/// file, in the parts of a `multipart/form-data` body split at `boundary`.
pub fn multipart(boundary: &str, model: &str, wav: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// The words in the endpoint's answer, or why there are none.
pub fn transcript(status: u16, answer: &Value) -> Result<String, String> {
    if let Some(text) = answer["text"]
        .as_str()
        .filter(|_| (200..300).contains(&status))
    {
        return Ok(text.trim().to_string());
    }
    let why = answer["error"]["message"]
        .as_str()
        .unwrap_or("no transcript in the answer");
    Err(format!("transcription failed ({status}): {why}"))
}

/// What `seconds` of audio cost at `per_minute` dollars, in millionths of a
/// dollar.
pub fn cost_micro_usd(seconds: f32, per_minute: f64) -> u64 {
    (f64::from(seconds.max(0.0)) / 60.0 * per_minute * 1e6).round() as u64
}

/// Transcribe a clip with the configured model.  Billed by its length.
pub fn transcribe(recording: &Recording) -> Result<String, String> {
    let cfg = crate::config::get();
    let (provider, model) = crate::config::provider_for(cfg, &cfg.stt_model)
        .ok_or_else(|| format!("no provider for the transcription model {}", cfg.stt_model))?;
    let key = crate::secrets::get(&provider.key_env)
        .ok_or_else(|| format!("{} is not set", provider.key_env))?;
    if !within_budget(cfg.budget_usd, session_spent_usd()) {
        return Err("the session's spending limit is reached".into());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .build()
        .into();
    let url = format!(
        "{}/audio/transcriptions",
        provider.base_url.trim_end_matches('/')
    );
    let mut response = agent
        .post(&url)
        .header("authorization", format!("Bearer {key}"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .send(&multipart(BOUNDARY, model, &wav(recording))[..])
        .map_err(|e| format!("transcription failed: {e}"))?;
    let status = response.status().as_u16();
    let answer: Value = response.body_mut().read_json().unwrap_or(Value::Null);
    let text = transcript(status, &answer)?;
    let seconds = recording.samples.len() as f32 / recording.sample_rate.max(1) as f32;
    add_session_cost(cost_micro_usd(seconds, cfg.stt_price_per_minute));
    Ok(text)
}
