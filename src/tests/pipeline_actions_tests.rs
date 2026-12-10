// ─── tests/pipeline_actions_tests.rs ──────────────────────────────────────────
// The lane pipeline is the only inference path, so it carries what the legacy
// single-call path used to: agent actions (settings lane), spoken MC lines,
// per-agent lane scope, and the rule for when a failed lane is worth a
// second paid call.

use crate::llm::backend::BackendError;
use crate::llm::json_repair::{sanitize_actions, take_lane_meta};
use crate::llm::lane_composition::{composition_context, composition_schema};
use crate::llm::lanes::LaneKind;
use crate::llm::pipeline::{PipelineBackend, PipelineEvent, filter_lane_output, run_pipeline};
use crate::llm::pipeline_filter::lane_in_scope;
use crate::llm::planner_heuristic::heuristic_plan;
use crate::llm::{LlmAction, LlmOutput, SamplingParams};
use crate::state::{AppState, ConversationMode};
use serde_json::{Value, json};

/// Backend that answers every call with the same result and counts calls.
struct Fixed {
    reply: Result<Value, BackendError>,
    calls: usize,
}

impl PipelineBackend for Fixed {
    fn infer_lane_json(
        &mut self,
        _system: &str,
        _user: &str,
        _schema: &Value,
        _sampling: &SamplingParams,
    ) -> anyhow::Result<Value> {
        self.calls += 1;
        self.reply.clone().map_err(Into::into)
    }
}

// ─── lane meta ────────────────────────────────────────────────────────────────

#[test]
fn take_lane_meta_extracts_mc_line_and_actions() {
    let mut update = json!({
        "sequencer": { "bpm": 140 },
        "mc_line": "  SELECTOR!  ",
        "save_project": true,
        "settings": { "persona": "DUB", "jam_bars": 8 }
    });
    let (mc_line, actions) = take_lane_meta(update.as_object_mut().unwrap());
    assert_eq!(mc_line.as_deref(), Some("SELECTOR!"));
    assert!(actions.iter().any(|a| matches!(a, LlmAction::SaveProject)));
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, LlmAction::SetPersona(p) if p == "DUB"))
    );
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, LlmAction::SetJamBars(b) if *b == 8.0))
    );
    // Only parameters are left for apply and for the UI's "what changed" row.
    assert_eq!(update, json!({ "sequencer": { "bpm": 140 } }));
}

#[test]
fn take_lane_meta_ignores_blank_mc_line() {
    let mut update = json!({ "mc_line": "   " });
    let (mc_line, actions) = take_lane_meta(update.as_object_mut().unwrap());
    assert!(mc_line.is_none() && actions.is_empty());
}

#[test]
fn spawn_agent_model_outside_the_offered_list_is_dropped() {
    let spawn = |model: &str| LlmAction::SpawnAgent {
        persona: "X".into(),
        scope: vec![],
        model: Some(model.into()),
        mode: None,
        tts: false,
    };
    let usable = vec!["openai:gpt-x".to_string()];
    let model_of = |a: &LlmAction| match a {
        LlmAction::SpawnAgent { model, .. } => model.clone(),
        _ => panic!("not a spawn"),
    };
    let out = sanitize_actions(
        vec![
            spawn("openai:gpt-x"),
            spawn("anthropic:claude-opus-5-5"),
            spawn("gemma"),
        ],
        false,
        &usable,
    );
    assert_eq!(model_of(&out[0]).as_deref(), Some("openai:gpt-x"));
    assert_eq!(model_of(&out[1]), None);
    assert_eq!(model_of(&out[2]), None);
}

#[test]
fn jam_turn_drops_set_style_but_user_turn_keeps_it() {
    let actions = || vec![LlmAction::SetStyle("acid".into()), LlmAction::SaveProject];
    assert_eq!(sanitize_actions(actions(), true, &[]).len(), 1);
    assert_eq!(sanitize_actions(actions(), false, &[]).len(), 2);
}

// ─── filtering + scope ────────────────────────────────────────────────────────

#[test]
fn only_the_settings_lane_may_carry_actions() {
    let raw =
        || json!({ "settings": { "dismiss": true }, "save_project": true, "mc_line": "BIG UP" });
    let settings = filter_lane_output(LaneKind::Settings, raw());
    assert!(settings.get("settings").is_some() && settings.get("save_project").is_some());
    let bass = filter_lane_output(LaneKind::Bass(0), raw());
    assert!(bass.get("settings").is_none() && bass.get("save_project").is_none());
    // Any lane may speak.
    assert_eq!(bass["mc_line"], "BIG UP");
}

#[test]
fn lane_scope_follows_control_cable_names() {
    let scope = vec!["bass".to_string(), "fx".to_string()];
    assert!(lane_in_scope(LaneKind::Bass(2), &scope));
    assert!(lane_in_scope(LaneKind::Fx, &scope));
    assert!(!lane_in_scope(LaneKind::KitA, &scope));
    assert!(!lane_in_scope(LaneKind::Settings, &scope));
    assert!(!lane_in_scope(LaneKind::Rack, &scope));
    // No cables: the agent controls everything.
    for lane in [LaneKind::Settings, LaneKind::KitB, LaneKind::Rack] {
        assert!(lane_in_scope(lane, &[]));
    }
}

#[test]
fn scoped_agent_only_runs_lanes_its_cables_reach() {
    let mut backend = Fixed {
        reply: Ok(json!({})),
        calls: 0,
    };
    let scope = vec!["fx".to_string()];
    let mut started = Vec::new();
    // "start a jam" misses the heuristic; the planner reply `{}` is invalid,
    // so the default plan (settings, voices, fx, …) is what gets filtered.
    run_pipeline(
        AppState::default(),
        "start a jam",
        &mut backend,
        &SamplingParams::default(),
        &scope,
        false,
        None,
        |e| {
            if let PipelineEvent::LaneStarted { lane } = e {
                started.push(lane);
            }
        },
        |_, _| {},
    );
    assert_eq!(started, vec![LaneKind::Fx]);
}

#[test]
fn scoped_agent_jam_cycle_falls_back_to_one_of_its_own_lanes() {
    let scope = vec!["fx".to_string()];
    for cycle in 0..4 {
        let mut backend = Fixed {
            reply: Ok(json!({})),
            calls: 0,
        };
        let mut state = AppState::default();
        state.llm.jam_cycle_count = cycle;
        let mut started = Vec::new();
        run_pipeline(
            state,
            "jam",
            &mut backend,
            &SamplingParams::default(),
            &scope,
            true,
            None,
            |e| {
                if let PipelineEvent::LaneStarted { lane } = e {
                    started.push(lane);
                }
            },
            |_, _| {},
        );
        assert_eq!(started, vec![LaneKind::Fx], "cycle {cycle}");
    }
}

// ─── retry rule ───────────────────────────────────────────────────────────────

fn lane_calls(reply: Result<Value, BackendError>) -> usize {
    let mut backend = Fixed { reply, calls: 0 };
    let _ = crate::llm::pipeline::infer_lane_with_retry(
        &mut backend,
        "system",
        "user",
        &json!({}),
        &SamplingParams::default(),
        LaneKind::Fx,
        false,
    );
    backend.calls
}

#[test]
fn provider_errors_and_billed_non_answers_are_not_retried() {
    assert_eq!(
        lane_calls(Err(BackendError::Auth(401, "bad key".into()))),
        1
    );
    assert_eq!(lane_calls(Err(BackendError::BudgetExhausted)), 1);
    assert_eq!(lane_calls(Err(BackendError::MaxTokens)), 1);
    assert_eq!(lane_calls(Err(BackendError::Refusal)), 1);
}

#[test]
fn garbled_reply_gets_one_retry() {
    assert_eq!(lane_calls(Err(BackendError::NonJson("oops".into()))), 2);
    assert_eq!(lane_calls(Ok(json!({ "fx": {} }))), 1);
}

// ─── routing, schema, prompt ──────────────────────────────────────────────────

#[test]
fn action_prompts_route_to_the_settings_lane() {
    let state = AppState::default();
    for prompt in [
        "spawn a drum specialist agent",
        "save the project",
        "switch to MC mode",
    ] {
        let plan = heuristic_plan(&state, prompt).unwrap_or_else(|| panic!("no plan: {prompt}"));
        assert_eq!(plan.lanes, vec![LaneKind::Settings], "{prompt}");
    }
}

#[test]
fn settings_schema_offers_actions_gated_by_autonomy_and_style_lock() {
    let mut state = AppState::default();
    state.llm.agent_autonomy = true;
    state.llm.style_lock = true;
    let props = |s: &AppState| {
        composition_schema(s, LaneKind::Settings)["properties"]["settings"]["properties"].clone()
    };
    let p = props(&state);
    for key in [
        "persona",
        "conversation_mode",
        "jam_bars",
        "send_hint",
        "broadcast_hint",
        "spawn_agent",
        "dismiss",
    ] {
        assert!(p.get(key).is_some(), "{key}");
    }
    assert!(p.get("style").is_none(), "style is user-fixed while locked");
    // A spawned agent's model is never the LLM's choice.
    assert!(p["spawn_agent"]["properties"].get("model").is_none());

    state.llm.agent_autonomy = false;
    state.llm.style_lock = false;
    let p = props(&state);
    assert!(p.get("spawn_agent").is_none() && p.get("dismiss").is_none());
    assert!(p.get("style").is_some());
    // Other lanes get no action menu.
    assert!(
        composition_schema(&state, LaneKind::Fx)["properties"]
            .get("settings")
            .is_none()
    );
}

#[test]
fn mc_mode_adds_mc_line_to_schema_and_prompt() {
    let mut state = AppState::default();
    state.llm.conversation_mode = ConversationMode::Producer;
    assert!(
        composition_schema(&state, LaneKind::Fx)["properties"]
            .get("mc_line")
            .is_none()
    );
    assert!(!composition_context(&state, LaneKind::Fx).contains("mc_line"));

    state.llm.conversation_mode = ConversationMode::Mc;
    assert!(
        composition_schema(&state, LaneKind::Fx)["properties"]
            .get("mc_line")
            .is_some()
    );
    let ctx = composition_context(&state, LaneKind::Fx);
    assert!(ctx.contains("mc_line") && ctx.contains("MC"));
}

#[test]
fn lane_prompt_carries_user_instructions_and_settings_actions() {
    let mut state = AppState::default();
    state.llm.user_instructions = "never touch the hi-hats".into();
    assert!(composition_context(&state, LaneKind::KitA).contains("never touch the hi-hats"));
    assert!(composition_context(&state, LaneKind::Settings).contains("ACTIONS"));
    assert!(!composition_context(&state, LaneKind::KitA).contains("ACTIONS"));
}

// ─── delivery to the UI ───────────────────────────────────────────────────────

#[test]
fn lane_applied_event_carries_actions_and_mc_line_out_of_the_update() {
    let state = std::sync::Arc::new(parking_lot::RwLock::new(AppState::default()));
    let (tx, rx) = crossbeam_channel::unbounded::<LlmOutput>();
    let mut lanes_ran = 0;
    crate::llm::pipeline_events::handle_pipeline_event(
        PipelineEvent::LaneApplied {
            lane: LaneKind::Settings,
            update: json!({
                "sequencer": { "bpm": 150 },
                "mc_line": "REWIND",
                "settings": { "conversation_mode": "dj", "style": "acid" }
            }),
            ms: 5,
        },
        &state,
        &tx,
        Some(7),
        "TEST",
        true, // jam turn: the style change must be dropped
        &mut lanes_ran,
    );
    assert_eq!(lanes_ran, 1);
    let out = rx.try_recv().unwrap();
    assert_eq!(out.mc_line.as_deref(), Some("REWIND"));
    assert_eq!(out.agent_id, Some(7));
    assert_eq!(out.actions.len(), 1);
    assert!(matches!(&out.actions[0], LlmAction::SetConversationMode(m) if m == "dj"));
    assert_eq!(
        out.param_update,
        Some(json!({ "sequencer": { "bpm": 150 } }))
    );
}

// ─── voice routing ────────────────────────────────────────────────────────────

#[test]
fn wired_tts_follows_the_agents_control_cable() {
    use crate::llm::jungle_mc::{configure, wired_tts};
    let mut state = AppState::default();
    state.llm.active_style = Some("jungle".into());
    let mut state = configure(state);
    let agent = state.llm_agents[0].id;
    let tts = state.tts_modules[0].id;
    assert_eq!(wired_tts(&state, agent).map(|t| t.id), Some(tts));
    assert!(
        wired_tts(&state, agent + 1000).is_none(),
        "an uncabled agent has no voice"
    );
    state.tts_modules[0].volume = 0.0;
    assert!(
        wired_tts(&state, agent).is_none(),
        "a muted module is not audible"
    );
}

// ─── live check (billed) ──────────────────────────────────────────────────────

#[test]
#[ignore = "bills one or two real calls to the model in IMPULSE_LIVE_MODEL (key from env or .env)"]
fn live_action_prompt_reaches_the_settings_lane() {
    let model = std::env::var("IMPULSE_LIVE_MODEL").expect("set IMPULSE_LIVE_MODEL");
    let mut backend =
        crate::llm::backend::HttpBackend::for_model(&model, crate::config::get(), None)
            .expect("usable <provider>:<model> id");
    let mut state = AppState::default();
    state.llm.agent_autonomy = true;
    let mut updates = Vec::new();
    run_pipeline(
        state,
        "spawn a drum specialist agent called DRUMS",
        &mut backend,
        &SamplingParams::default(),
        &[],
        false,
        None,
        |e| {
            if let PipelineEvent::LaneApplied { lane, update, .. } = e {
                updates.push((lane, update));
            }
        },
        |_, _| {},
    );
    println!("billed: {:?}\n{updates:?}", backend.usage);
    let (lane, mut update) = updates.pop().expect("one lane applied");
    assert_eq!(lane, LaneKind::Settings);
    let (_, actions) = take_lane_meta(update.as_object_mut().unwrap());
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, LlmAction::SpawnAgent { persona, .. } if persona.eq_ignore_ascii_case("DRUMS"))),
        "expected a spawn_agent action, got {actions:?}"
    );
}
