// ─── api/preset.rs ───────────────────────────────────────────────────────────
// `POST /api/preset` — swap the LLM agent roster to one of the baked-in
// presets (Solo / Duo / Swarm / Crew / Voices) from `state::agent_presets`.
// Each preset defines a set of (persona, scope, role) agents; the handler
// clears the current roster, spawns fresh agents that inherit the global
// model, and wires them to their targets.
//
// Lifted out of api/mod.rs so that file stays under the 1000-line cap.

use axum::{Json, extract::State as AxumState, http::StatusCode};

use super::{ApiState, OkResponse, PresetRequest, api_log};

pub async fn post_preset(
    AxumState(api): AxumState<ApiState>,
    Json(req): Json<PresetRequest>,
) -> Result<Json<OkResponse>, StatusCode> {
    let preset = crate::state::AGENT_PRESETS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(&req.name))
        .ok_or(StatusCode::NOT_FOUND)?;

    // Do everything in a single write lock — no snapshot+swap race.
    let mut agent_names = Vec::new();
    {
        let mut s = api.app_state.write();
        // Choosing a preset via the API is the same decision as picking
        // one in Rack Setup: close the wizard and remember it.
        s.wizard_dismiss_requested = Some(true);

        // Remove all existing agents
        let old_ids: Vec<u32> = s.llm_agents.iter().map(|a| a.id).collect();
        for id in &old_ids {
            s.rack.remove_module(*id);
        }
        s.llm_agents.clear();

        // Spawn agents from the preset (inline, no full-state swap).
        for pa in preset.agents {
            let scope: Vec<String> = pa.scope.iter().map(|sc| sc.to_string()).collect();

            let id = s.rack.add_module(crate::state::ModuleKind::LlmAgent);
            let mut agent = crate::state::LlmAgentState::from_singleton(id, &s.llm);
            agent.persona_name = pa.persona.to_string();
            agent.scope = scope.clone();
            agent.role = pa.role;
            agent.model = None;

            let targets: Vec<u32> = if scope.is_empty() {
                s.rack
                    .modules
                    .iter()
                    .filter(|m| {
                        !matches!(
                            m.kind,
                            crate::state::ModuleKind::MasterOutput
                                | crate::state::ModuleKind::LlmAgent
                                | crate::state::ModuleKind::LlmConsole
                        )
                    })
                    .map(|m| m.id)
                    .collect()
            } else {
                s.rack
                    .modules
                    .iter()
                    .filter(|m| {
                        scope
                            .iter()
                            .any(|sc| crate::state::rack_kind_name_matches(m.kind, sc))
                    })
                    .map(|m| m.id)
                    .collect()
            };
            for tid in &targets {
                s.rack.connect_control(id, *tid);
            }
            s.llm_agents.push(agent);
            agent_names.push(pa.persona);
        }
    }

    let msg = format!(
        "[API] preset '{}': {} agents ({})",
        preset.name,
        agent_names.len(),
        agent_names.join(", ")
    );
    api_log(&api, msg.clone());

    Ok(Json(OkResponse {
        ok: true,
        message: Some(msg),
    }))
}
