// ─── state/agent_presets.rs ───────────────────────────────────────────────────
// Suggested multi-agent line-ups for the setup wizard and `POST /api/preset`.
// Every preset agent inherits the global model.

use super::AgentRole;

/// One agent in a preset configuration.
pub struct PresetAgent {
    /// Display name / persona.
    pub persona: &'static str,
    /// Scope strings (empty = controls everything).
    pub scope: &'static [&'static str],
    pub role: AgentRole,
}

/// A suggested multi-agent configuration.
pub struct AgentPreset {
    pub name: &'static str,
    pub description: &'static str,
    pub agents: &'static [PresetAgent],
}

pub const AGENT_PRESETS: &[AgentPreset] = &[
    AgentPreset {
        name: "Solo",
        description: "1 agent — single full-control agent",
        agents: &[PresetAgent {
            persona: "PULSE",
            scope: &[],
            role: AgentRole::Producer,
        }],
    },
    AgentPreset {
        name: "Duo",
        description: "2 agents — bass specialist + drums/FX",
        agents: &[
            PresetAgent {
                persona: "ACID",
                scope: &["bass", "sequencer"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "RHYTHM",
                scope: &["kit_a", "kit_b", "fx"],
                role: AgentRole::Specialist,
            },
        ],
    },
    AgentPreset {
        name: "Swarm",
        description: "4 agents — lead + 3 scoped helpers (bass / drums / fx)",
        agents: &[
            PresetAgent {
                persona: "PULSE",
                scope: &[],
                role: AgentRole::Producer,
            },
            PresetAgent {
                persona: "ACID",
                scope: &["bass"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "DRUMS",
                scope: &["kit_a", "kit_b"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "FX",
                scope: &["fx"],
                role: AgentRole::Specialist,
            },
        ],
    },
    AgentPreset {
        name: "Crew",
        description: "5 agents — conductor + 4 scoped specialists",
        agents: &[
            PresetAgent {
                persona: "CONDUCTOR",
                scope: &["sequencer"],
                role: AgentRole::Producer,
            },
            PresetAgent {
                persona: "BASS",
                scope: &["bass"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "DRUMS",
                scope: &["kit_a", "kit_b"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "KEYS",
                scope: &["hoover", "an1x"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "FX",
                scope: &["fx"],
                role: AgentRole::Specialist,
            },
        ],
    },
    AgentPreset {
        name: "Voices",
        description: "5 agents — one agent per voice",
        agents: &[
            PresetAgent {
                persona: "PULSE",
                scope: &[],
                role: AgentRole::Producer,
            },
            PresetAgent {
                persona: "ACID",
                scope: &["bass", "sequencer"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "DRUMS",
                scope: &["kit_a", "kit_b", "amen"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "SYNTH",
                scope: &["hoover", "an1x", "noise"],
                role: AgentRole::Specialist,
            },
            PresetAgent {
                persona: "FX",
                scope: &["fx", "lfo"],
                role: AgentRole::Specialist,
            },
        ],
    },
];

/// Return a style-flavored display name for an agent preset.  The underlying
/// `AgentPreset::name` (`"Crew"`, `"Solo"`, …) remains the canonical id used
/// by the API and tests; this helper just re-labels it for the UI.  Only the
/// `Crew` preset is renamed today — the plan calls out `Crew → Band / Posse
/// / Squad / Ensemble per style`.
pub fn styled_preset_name(preset_name: &'static str, style_id: Option<&str>) -> &'static str {
    if preset_name != "Crew" {
        return preset_name;
    }
    match style_id {
        // Posse — MC/rave lineage, sound-system heritage.
        Some("jungle" | "drum_and_bass" | "uk_garage" | "dubstep" | "breakcore") => "Posse",
        // Squad — hard, aggressive, tight-knit kit.
        Some("gabber" | "early_rave" | "darksynth" | "electro") => "Squad",
        // Band — retro, song-oriented.
        Some("synthwave" | "vaporwave" | "lo_fi_hip_hop") => "Band",
        // Ensemble — contemplative / orchestral.
        Some(
            "ambient_house" | "ambient_techno" | "dark_ambient" | "space_ambient" | "meditation"
            | "baroque_bach" | "idm",
        ) => "Ensemble",
        _ => "Crew",
    }
}
