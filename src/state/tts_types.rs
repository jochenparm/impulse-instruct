// ─── state/tts_types.rs ──────────────────────────────────────────────────────
// TTS-related types: conversation mode, per-module TTS voice settings.

use serde::{Deserialize, Serialize};

/// How the AI persona presents itself in the `_comment` field.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub enum ConversationMode {
    Off, // no commentary shown; brief technical label only
    #[default]
    Producer, // candid — what changed and why it serves the music
    Dj,  // hype DJ persona, cheesy party energy
    Mc,  // jungle/rave MC — "selector!", "junglist massive!", "rewind!"
}

impl ConversationMode {
    /// Case-insensitive parse from the LLM's `mode` field.  Unknown
    /// strings (typos, future modes, empty input) fall back to
    /// `Producer` — the safe default that emits readable comments.
    /// Pure helper so the parser logic is unit-testable independent
    /// of the ui::llm_drain dispatch path.
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "off" => Self::Off,
            "dj" => Self::Dj,
            "mc" => Self::Mc,
            _ => Self::Producer,
        }
    }
}

/// The voice a TTS module speaks with: its `voice_ref` when that names one
/// of the configured voices, otherwise none — a module stays silent until
/// the user picks a voice (old sessions carry `default` / `mc`).  Pure.
pub fn tts_voice<'a>(configured: &'a [String], voice_ref: &str) -> Option<&'a str> {
    configured
        .iter()
        .map(String::as_str)
        .find(|voice| *voice == voice_ref)
}

/// Per-module speech settings.  Keyed by the TTS rack module's
/// `id` in `AppState.tts_modules`.  An agent speaks through a TTS module when
/// a control cable connects the agent to the TTS module.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TtsModuleState {
    pub id: u32,
    /// Voice name — one of `tts_voices` in config.json.  Empty (or any
    /// other value) means the module does not speak.
    #[serde(default)]
    pub voice_ref: String,
    /// Snap synthesised voice to the nearest in-key note.
    #[serde(default)]
    pub pitch_snap: bool,
    /// Per-module output volume multiplier (0.0..=1.5).  Scales the TTS
    /// bus signal before it's mixed into the master; defaults to 1.0.
    /// Modulatable via the `TtsVolume` LFO target.
    #[serde(default = "default_tts_volume")]
    pub volume: f32,
    /// Offline mic processing, applied before speech enters the audio bus.
    #[serde(default)]
    pub pitch_st: f32,
    #[serde(default)]
    pub mic_drive: f32,
    #[serde(default)]
    pub room_mix: f32,
    /// Backing-track gain while speaking (1 = no ducking).
    #[serde(default = "default_music_duck")]
    pub music_duck: f32,
}

fn default_music_duck() -> f32 {
    0.35
}

fn default_tts_volume() -> f32 {
    1.0
}

impl TtsModuleState {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            voice_ref: String::new(),
            pitch_snap: false,
            volume: default_tts_volume(),
            pitch_st: 0.0,
            mic_drive: 0.0,
            room_mix: 0.0,
            music_duck: default_music_duck(),
        }
    }
}
