// ─── llm/tts.rs ───────────────────────────────────────────────────────────────
// Speech through OpenAI's Realtime API (WebSocket): connect, send one line of
// text, collect the audio the model speaks, push it to the audio ring buffer.
//
//   speak_tts() — spawns a worker; FX (reverb, bitcrush, …) are applied
//                 downstream by the DSP via the Tts rack voice route.
//
// The classic one-shot speech endpoint's models are being retired, so this
// uses the session API even though it only ever sends a single line.
// shortcut: one connection per line; keep a session open if latency matters.

use crate::audio::TtsSink;
use crate::state::TtsModuleState;
use serde_json::{Value, json};
use std::time::Duration;

/// Realtime `audio/pcm` output: 16-bit little-endian mono at this rate.
const REALTIME_RATE: u32 = 24_000;
/// Refuse to buffer more than ~3 minutes of speech for one line.
const MAX_PCM_BYTES: usize = 8 * 1024 * 1024;

/// Prepare LLM text for synthesis: drop control characters (newlines,
/// tabs, escape codes) and cap at 200 characters.  Pure.
pub fn sanitize_tts_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>()
        .trim()
        .to_string()
}

// ── Realtime wire format (pure) ───────────────────────────────────────────────

/// `https://api.openai.com/v1` + model → `wss://api.openai.com/v1/realtime?model=…`.
pub fn realtime_url(base_url: &str, model: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let ws = match base.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}"),
        None => format!("ws://{}", base.strip_prefix("http://").unwrap_or(base)),
    };
    format!("{ws}/realtime?model={model}")
}

/// Session setup: audio out only, 24 kHz PCM, the chosen voice, and no
/// turn detection so the server never waits for microphone input.
pub fn session_update(voice: &str, instructions: &str) -> Value {
    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "output_modalities": ["audio"],
            "instructions": instructions,
            "audio": {
                "input": { "turn_detection": null },
                "output": {
                    "format": { "type": "audio/pcm", "rate": REALTIME_RATE },
                    "voice": voice
                }
            }
        }
    })
}

/// The line to speak, as a user text message.
pub fn user_text_item(text: &str) -> Value {
    json!({
        "type": "conversation.item.create",
        "item": {
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }]
        }
    })
}

/// What one server event means for a client that only wants the audio.
#[derive(Debug, PartialEq)]
pub enum SpeechEvent {
    /// A chunk of PCM16 audio.
    Audio(Vec<u8>),
    /// What the model actually said (it is a speech model, not a reader:
    /// this is how a paraphrase gets noticed).
    Transcript(String),
    /// The response finished; carries the tokens it was billed.
    Done(u64),
    Failed(String),
    /// Anything else (session events, transcripts, …).
    Other,
}

pub fn parse_speech_event(event: &Value) -> SpeechEvent {
    use base64::Engine as _;
    match event["type"].as_str() {
        Some("response.output_audio.delta") => event["delta"]
            .as_str()
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .map_or(SpeechEvent::Other, SpeechEvent::Audio),
        Some("response.output_audio_transcript.done") => event["transcript"]
            .as_str()
            .map_or(SpeechEvent::Other, |t| {
                SpeechEvent::Transcript(t.to_string())
            }),
        Some("response.done") => {
            let response = &event["response"];
            match response["status"].as_str() {
                Some("completed") => {
                    SpeechEvent::Done(response["usage"]["total_tokens"].as_u64().unwrap_or(0))
                }
                status => {
                    let details = &response["status_details"];
                    let why = details["error"]["message"]
                        .as_str()
                        .or_else(|| details["reason"].as_str())
                        .unwrap_or("no reason given");
                    SpeechEvent::Failed(format!(
                        "response {}: {why}",
                        status.unwrap_or("ended without a status")
                    ))
                }
            }
        }
        Some("error") => SpeechEvent::Failed(
            event["error"]["message"]
                .as_str()
                .unwrap_or("unspecified error")
                .to_string(),
        ),
        _ => SpeechEvent::Other,
    }
}

/// PCM16 little-endian frames → mono f32 at `target_sr` (channels averaged,
/// linear-interpolation resample).  A trailing partial frame is ignored.
pub(crate) fn pcm16_to_mono_f32(
    pcm: &[u8],
    channels: u16,
    src_rate: u32,
    target_sr: u32,
) -> Vec<f32> {
    let frame_bytes = channels.max(1) as usize * 2;
    let mono: Vec<f32> = pcm
        .chunks_exact(frame_bytes)
        .map(|frame| {
            let sum: f32 = frame
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| crate::audio::audio_load::i16_pcm_to_f32(i16::from_le_bytes(*s)))
                .sum();
            sum / channels.max(1) as f32
        })
        .collect();
    if src_rate == target_sr || mono.is_empty() || src_rate == 0 {
        return mono;
    }
    let ratio = target_sr as f64 / src_rate as f64;
    let new_len = ((mono.len() as f64) * ratio).round() as usize;
    let step = 1.0 / ratio; // src-sample step per output-sample
    (0..new_len)
        .map(|i| {
            let src_pos = i as f64 * step;
            let idx = src_pos as usize;
            let frac = (src_pos - idx as f64) as f32;
            let a = mono.get(idx).copied().unwrap_or(0.0);
            let b = mono.get(idx + 1).copied().unwrap_or(a);
            a + (b - a) * frac
        })
        .collect()
}

// ── Realtime call (the only network code) ─────────────────────────────────────

/// Letters and digits only, lower-cased: enough to tell "said the line"
/// from "said something else".  Pure.
pub fn same_words(a: &str, b: &str) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    norm(a) == norm(b)
}

/// One spoken line as it came back from the model.
pub(crate) struct Spoken {
    /// PCM16 little-endian mono at `REALTIME_RATE`.
    pub pcm: Vec<u8>,
    /// Tokens billed for the response.
    pub tokens: u64,
    /// What the model said, per its own transcript.
    pub transcript: String,
}

/// Speak `text` once over a fresh Realtime connection.
pub(crate) fn realtime_speak(
    url: &str,
    key: &str,
    voice: &str,
    instructions: &str,
    text: &str,
) -> Result<Spoken, String> {
    use tungstenite::client::IntoClientRequest;
    use tungstenite::stream::MaybeTlsStream;
    use tungstenite::{Message, connect};

    let mut request = url.into_client_request().map_err(|e| e.to_string())?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {key}")
            .parse()
            .map_err(|_| "API key is not a valid header value".to_string())?,
    );
    let (mut ws, _) = connect(request).map_err(|e| format!("connect: {e}"))?;
    // A stalled server must not hold the speech lock forever.
    let timeout = Some(Duration::from_secs(30));
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(timeout).ok(),
        MaybeTlsStream::Rustls(s) => s.get_mut().set_read_timeout(timeout).ok(),
        _ => None,
    };
    for event in [
        session_update(voice, instructions),
        user_text_item(text),
        json!({ "type": "response.create" }),
    ] {
        ws.send(Message::text(event.to_string()))
            .map_err(|e| format!("send: {e}"))?;
    }
    let mut pcm = Vec::new();
    let mut transcript = String::new();
    let tokens = loop {
        let message = ws.read().map_err(|e| format!("read: {e}"))?;
        let Message::Text(body) = message else {
            if message.is_close() {
                return Err("server closed the connection".into());
            }
            continue;
        };
        let event: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        match parse_speech_event(&event) {
            SpeechEvent::Audio(chunk) => {
                pcm.extend_from_slice(&chunk);
                if pcm.len() > MAX_PCM_BYTES {
                    return Err("audio exceeded the per-line limit".into());
                }
            }
            SpeechEvent::Transcript(said) => {
                if !same_words(&said, text) {
                    log::warn!("TTS: asked for \"{text}\" but the model said \"{said}\"");
                }
                transcript = said;
            }
            SpeechEvent::Done(tokens) => break tokens,
            SpeechEvent::Failed(why) => return Err(why),
            SpeechEvent::Other => {}
        }
    };
    let _ = ws.close(None);
    Ok(Spoken {
        pcm,
        tokens,
        transcript,
    })
}

/// Speak `text` through the module's voice, pushing the rendered samples to
/// the audio ring buffer.  A module without a configured voice stays silent:
/// speech is opt-in per module.  Failures are logged, never fatal.
pub fn speak_tts(text: &str, tts: &TtsModuleState, tts_tx: &TtsSink) {
    let clean = sanitize_tts_text(text);
    if clean.is_empty() {
        return;
    }
    let cfg = crate::config::get();
    let Some(voice) = crate::state::tts_types::tts_voice(&cfg.tts_voices, &tts.voice_ref) else {
        log::info!(
            "TTS: module {} has no voice selected — pick one in its panel to hear: {clean}",
            tts.id
        );
        return;
    };
    let Some((provider, model)) = crate::config::provider_for(cfg, &cfg.tts_model) else {
        log::warn!(
            "TTS: tts_model '{}' in config.json is not <provider>:<model>",
            cfg.tts_model
        );
        return;
    };
    let Some(key) = crate::secrets::get(&provider.key_env) else {
        log::warn!("TTS: {} is not set (environment or .env)", provider.key_env);
        return;
    };
    if crate::state::jam_tools::budget_exhausted(
        crate::llm::backend::session_tokens(),
        cfg.token_budget,
    ) {
        log::warn!("TTS: session token budget reached — not speaking");
        return;
    }
    let url = realtime_url(&provider.base_url, model);
    let voice = voice.to_string();

    // Spawn a blocking thread so we don't block the LLM inference loop.
    let sink = tts_tx.clone();
    let mic = tts.clone();
    let root_note = 0u8; // caller can extend later
    let scale = crate::state::Scale::default();
    std::thread::spawn(move || {
        static SPEECH: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let Ok(_guard) = SPEECH.try_lock() else {
            log::debug!("TTS: skipped overlapping speech request");
            return;
        };
        let Spoken {
            pcm,
            tokens,
            transcript,
        } = match realtime_speak(&url, &key, &voice, &cfg.tts_instructions, &clean) {
            Ok(spoken) => spoken,
            Err(e) => {
                log::warn!("TTS: {e}");
                return;
            }
        };
        crate::llm::backend::add_session_tokens(tokens);
        let target_sr = sink.target_sr;
        let mut samples = pcm16_to_mono_f32(&pcm, 1, REALTIME_RATE, target_sr);
        if samples.is_empty() {
            log::warn!("TTS: the model returned no audio");
            return;
        }
        if mic.pitch_snap
            && let Some(hz) = detect_pitch_hz(&samples, target_sr as f32)
        {
            let detected_midi = crate::audio::dsp::hz_to_midi(hz).round() as u8;
            let snapped_midi = crate::state::snap_to_scale(detected_midi, root_note, scale);
            samples = resample_pitch_shift(&samples, snapped_midi as f32 - detected_midi as f32);
        }
        if mic.pitch_st.abs() > 0.01 {
            samples = resample_pitch_shift(&samples, mic.pitch_st.clamp(-12.0, 12.0));
        }
        samples = super::tts_effects::process_mic(&samples, target_sr, mic.mic_drive, mic.room_mix);
        let mut tx = sink.tx.lock();
        let pushed = samples.iter().filter(|s| tx.push(**s).is_ok()).count();
        log::info!(
            "TTS: '{voice}' said \"{transcript}\" ({pushed}/{} samples queued, {tokens} tokens)",
            samples.len()
        );
    });
}

/// Detect the dominant fundamental frequency (Hz) of `samples` at `sample_rate` Hz.
fn detect_pitch_hz(samples: &[f32], sample_rate: f32) -> Option<f32> {
    const WINDOW: usize = 4096;
    if samples.len() < WINDOW {
        return None;
    }
    let start = (samples.len() / 4).min(samples.len() - WINDOW);
    let w = &samples[start..start + WINDOW];

    let zero: f32 = w.iter().map(|s| s * s).sum();
    if zero < 1e-6 {
        return None;
    }

    let min_lag = (sample_rate / 500.0) as usize;
    let max_lag = (sample_rate / 50.0) as usize;

    let mut best_lag = 0usize;
    let mut best_corr = 0.0_f32;

    for lag in min_lag..=max_lag.min(WINDOW / 2) {
        let corr: f32 = w[..WINDOW - lag]
            .iter()
            .zip(&w[lag..])
            .map(|(a, b)| a * b)
            .sum::<f32>()
            / zero;
        if corr > best_corr {
            best_corr = corr;
            best_lag = lag;
        }
    }

    if best_corr < 0.25 || best_lag == 0 {
        return None;
    }

    Some(sample_rate / best_lag as f32)
}

/// Resample `samples` to shift pitch by `semitones` using linear interpolation.
pub(crate) fn resample_pitch_shift(samples: &[f32], semitones: f32) -> Vec<f32> {
    let ratio = 2.0_f32.powf(semitones / 12.0);
    let new_len = (samples.len() as f32 / ratio) as usize;
    let mut out = Vec::with_capacity(new_len);
    for i in 0..new_len {
        let src = i as f32 * ratio;
        let idx = src as usize;
        let frac = src - idx as f32;
        let a = samples.get(idx).copied().unwrap_or(0.0);
        let b = samples.get(idx + 1).copied().unwrap_or(0.0);
        out.push(a + (b - a) * frac);
    }
    out
}
