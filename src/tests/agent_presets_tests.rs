// ─── tests/agent_presets_tests.rs ─────────────────────────────────────────────
// Agent line-up presets (src/state/agent_presets.rs) and the per-turn agent
// context (src/llm/mod.rs).

use crate::llm::turn_context;
use crate::state::{AGENT_PRESETS, AgentRole, AppState, spawn_agent, styled_preset_name};

#[test]
fn presets_are_named_and_never_empty() {
    let names: Vec<&str> = AGENT_PRESETS.iter().map(|p| p.name).collect();
    assert_eq!(names, ["Solo", "Duo", "Swarm", "Crew", "Voices"]);
    assert!(AGENT_PRESETS.iter().all(|p| !p.agents.is_empty()));
    assert_eq!(AGENT_PRESETS[0].agents.len(), 1);
    assert!(
        AGENT_PRESETS[0].agents[0].scope.is_empty(),
        "Solo controls everything"
    );
}

#[test]
fn only_crew_is_renamed_per_style() {
    assert_eq!(styled_preset_name("Crew", Some("jungle")), "Posse");
    assert_eq!(styled_preset_name("Crew", Some("synthwave")), "Band");
    assert_eq!(styled_preset_name("Crew", None), "Crew");
    assert_eq!(styled_preset_name("Solo", Some("jungle")), "Solo");
}

#[test]
fn turn_context_without_agent_uses_the_global_settings() {
    let mut state = AppState::default();
    state.llm.model = "openai:gpt-x".to_string();
    let ctx = turn_context(&state, None);
    assert_eq!(ctx.model, "openai:gpt-x");
    assert_eq!(ctx.label, "default");
    assert!(ctx.scope.is_empty());
    // An id that no longer exists behaves the same.
    assert_eq!(turn_context(&state, Some(9999)).model, "openai:gpt-x");
}

#[test]
fn turn_context_applies_the_agents_overrides() {
    let mut state = AppState::default();
    state.llm.model = "openai:gpt-x".to_string();
    let scope = vec!["bass".to_string()];
    let (state, inherit) = spawn_agent(state, "ACID", &scope, AgentRole::Specialist, None);
    let (mut state, own) = spawn_agent(
        state,
        "FX",
        &[],
        AgentRole::Specialist,
        Some("anthropic:claude-haiku-5-5".to_string()),
    );
    let agent = state
        .llm_agents
        .iter_mut()
        .find(|a| a.id == inherit)
        .unwrap();
    agent.heat = 0.9;
    agent.user_instructions = "stay sparse".to_string();

    let ctx = turn_context(&state, Some(inherit));
    assert_eq!(
        ctx.model, "openai:gpt-x",
        "no override inherits the global model"
    );
    assert_eq!(ctx.label, "ACID");
    assert_eq!(ctx.snap.llm.persona_name, "ACID");
    assert_eq!(ctx.snap.llm.heat, 0.9);
    assert_eq!(ctx.snap.llm.user_instructions, "stay sparse");
    assert!(
        ctx.scope.contains(&"bass".to_string()),
        "scope comes from the control cables"
    );

    assert_eq!(
        turn_context(&state, Some(own)).model,
        "anthropic:claude-haiku-5-5"
    );
}

#[test]
fn fmt_tokens_is_compact() {
    use crate::ui::fmt_tokens;
    assert_eq!(fmt_tokens(950), "950");
    assert_eq!(fmt_tokens(12_300), "12.3k");
    assert_eq!(fmt_tokens(2_000_000), "2.0M");
}
