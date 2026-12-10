// ─── llm/types.rs ────────────────────────────────────────────────────────────
// Shared message and output structs for the LLM thread.

use crate::state::AppState;

/// Messages sent **to** the LLM thread from the UI / HTTP layer.
#[derive(Clone, Debug)]
pub enum LlmInput {
    Infer {
        prompt: String,
        one_shot: bool,
        #[allow(dead_code)]
        agent_id: Option<u32>,
    },
    /// Change the global (console) model.  Resets every agent override to
    /// `None` so all agents inherit the new global; an agent wanting its own
    /// model re-picks via its dropdown (the UI writes that straight to state,
    /// and the model is resolved per turn).
    SwitchModel(String),
}

/// Actions the LLM can request the UI perform beyond a simple param update.
#[derive(Clone, Debug)]
pub enum LlmAction {
    SaveProject,
    SetHeat(f32),
    SetStyle(String),
    SetPersona(String),
    SetConversationMode(String),
    SetJamBars(f32),
    SpawnAgent {
        persona: String,
        scope: Vec<String>,
        model: Option<String>,
        /// Conversation mode override ("off" | "producer" | "dj" | "mc").
        /// When Some("mc"), the UI dispatch also auto-wires TTS even if
        /// `tts` is false — MC without voice isn't meaningful.
        mode: Option<String>,
        /// When true, spawn a Tts module alongside the agent and wire a
        /// control cable from agent → TTS (mirrors the /api/rack/agent
        /// `tts: true` path).
        tts: bool,
    },
    DismissAgent,
    /// Send a structured hint to another agent by persona name.
    SendHint {
        to: String,
        hint: String,
    },
    /// Fan a hint to every agent whose `scope` contains the given
    /// label (e.g. `"bass"` reaches every bass-scoped agent).  Used
    /// for "everyone go half-time for the next 8 bars" one-shots
    /// where a single SendHint per agent would burn many slots.
    /// Empty `scope` means "every enabled agent" (admin-only — the
    /// schema doesn't expose that path to the LLM).
    BroadcastHint {
        scope: String,
        hint: String,
    },
}

/// Output emitted by the LLM thread back to the UI / HTTP layer.
#[derive(Clone, Debug, Default)]
pub struct LlmOutput {
    pub text: String,
    pub param_update: Option<serde_json::Value>,
    pub tokens_per_sec: f32,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub context_used: usize,
    pub is_jam: bool,
    /// Reasoning extracted from the "_thinking" JSON field.
    pub thinking: Option<String>,
    /// MC crowd line — spoken via TTS in MC/DJ mode; displayed in log with a marker.
    pub mc_line: Option<String>,
    /// Snapshot of `AppState` taken immediately before the param update was applied.
    /// The UI uses this to push a correct undo entry.
    pub before_state: Option<Box<AppState>>,
    /// Actions extracted from the JSON response (save_project, heat, settings changes).
    pub actions: Vec<LlmAction>,
    /// Which agent produced this output (None = singleton/legacy).
    pub agent_id: Option<u32>,
}
