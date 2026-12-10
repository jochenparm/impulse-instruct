// ─── llm/mod.rs ──────────────────────────────────────────────────────────────
// LLM inference thread: one lane-pipeline turn per request against a cloud
// model, or a canned mock turn when no usable model is configured.  Talks to
// the UI via crossbeam channels.

pub mod backend;
pub mod few_shot;
pub mod instructions;
pub mod json_repair;
pub mod jungle;
pub mod jungle_mc;
pub mod lane_composition;
pub mod lane_eval;
pub mod lane_scheduler;
pub mod lanes;
pub mod mock;
pub mod pipeline;
pub mod pipeline_events;
pub mod pipeline_filter;
pub mod planner;
pub mod planner_heuristic;
pub mod planner_jam;
pub mod prompt_summary;
pub mod schema;
pub mod styles;
pub mod tts;
pub mod tts_effects;
pub mod tts_service;
pub mod types;

pub use json_repair::extract_llm_actions;
pub use mock::mock_response;
pub use schema::param_json_schema;
pub use tts::speak_tts;
pub use types::{LlmAction, LlmInput, LlmOutput};

use crossbeam_channel::{Receiver, Sender};
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::Instant;

use crate::config::Config;
use crate::state::{AppState, ConversationMode};
use backend::{BackendError, HttpBackend};

/// Everything one turn needs that depends on which agent is speaking.
pub struct TurnContext {
    /// `<provider>:<model>` — the agent's override or the global model.
    pub model: String,
    /// Persona shown in logs.
    pub label: String,
    /// Lanes the agent may run, from its control cables (empty = all).
    pub scope: Vec<String>,
    /// State snapshot with the agent's persona, style, mode, instructions
    /// and heat patched in.  Only used for prompt building — results land in
    /// the live state.
    pub snap: AppState,
}

/// Resolve the agent's settings for a turn.  An unknown or missing agent id
/// falls back to the global settings.  Pure.
pub fn turn_context(state: &AppState, agent_id: Option<u32>) -> TurnContext {
    let mut snap = state.clone();
    let Some(agent) = agent_id.and_then(|id| state.llm_agents.iter().find(|a| a.id == id)) else {
        return TurnContext {
            model: state.llm.model.clone(),
            label: "default".into(),
            scope: Vec::new(),
            snap,
        };
    };
    snap.llm.conversation_mode = agent.conversation_mode.clone();
    snap.llm.active_style = agent.active_style.clone();
    snap.llm.custom_style_text = agent.custom_style_text.clone();
    snap.llm.persona_name = agent.persona_name.clone();
    snap.llm.user_instructions = agent.user_instructions.clone();
    snap.llm.heat = agent.heat;
    TurnContext {
        model: agent
            .model
            .clone()
            .unwrap_or_else(|| state.llm.model.clone()),
        label: agent.persona_name.clone(),
        scope: crate::state::scope_from_control_cables(&state.rack, agent.id),
        snap,
    }
}

/// Publish whether the global model is usable: sets `is_mock`, clears
/// `llm_initializing` and tells the user which model is live or why not.
fn announce_model(state: &Arc<RwLock<AppState>>, tx: &Sender<LlmOutput>, mock: bool, cfg: &Config) {
    let model = state.read().llm.model.clone();
    let ready = HttpBackend::for_model(&model, cfg, None).map(|_| ());
    let status = match &ready {
        _ if mock => "[ Mock mode (--mock): no real inference ]".to_string(),
        Ok(()) => format!("[ Model: {model} ]"),
        Err(e) => {
            log::warn!("LLM: {e} — running in mock mode");
            format!("[ {e} — mock mode: synth works, prompts get canned responses ]")
        }
    };
    {
        let mut s = state.write();
        s.llm.is_mock = mock || ready.is_err();
        s.llm.llm_initializing = false;
        s.llm.last_response = status.clone();
    }
    let _ = tx.try_send(LlmOutput {
        text: status,
        ..LlmOutput::default()
    });
}

/// A cloud turn that could not run: count it for the jam back-off, tell the
/// user, and keep the jam loop's hand-off alive so the UI schedules the next
/// attempt with back-off.
fn fail_cloud_turn(
    state: &Arc<RwLock<AppState>>,
    tx: &Sender<LlmOutput>,
    agent_id: Option<u32>,
    one_shot: bool,
    err: &BackendError,
) {
    log::error!("LLM: {err}");
    {
        let mut s = state.write();
        s.llm.call_failures = s.llm.call_failures.saturating_add(1);
        s.llm.is_inferring = false;
        if let Some(a) = agent_id.and_then(|id| s.llm_agents.iter_mut().find(|a| a.id == id)) {
            a.is_inferring = false;
        }
    }
    let _ = tx.try_send(LlmOutput {
        text: format!("LLM error: {err}"),
        agent_id,
        ..LlmOutput::default()
    });
    if !one_shot {
        let _ = tx.try_send(LlmOutput {
            text: "[jam_cycle_done]".to_string(),
            is_jam: true,
            ..LlmOutput::default()
        });
    }
}

pub fn run_llm_loop(
    state: Arc<RwLock<AppState>>,
    input_rx: Receiver<LlmInput>,
    output_tx: Sender<LlmOutput>,
    mock: bool,
    tts_tx: crate::audio::TtsSink,
) {
    let cfg = crate::config::get();
    announce_model(&state, &output_tx, mock, cfg);

    // Session token spend.  Owned by this thread because AppState is rolled
    // back by undo / reset / project load; `llm.tokens_used` only mirrors it.
    let mut spent: u64 = 0;
    let mut last_mc_call: Option<Instant> = None;
    let mut mc_call_index = 0usize;

    while let Ok(input) = input_rx.recv() {
        let (prompt, one_shot, agent_id) = match input {
            LlmInput::SwitchModel(id) => {
                log::info!("LLM: switching global model to {id}");
                {
                    // The console is the master switch: agents inherit again.
                    let mut s = state.write();
                    for a in s.llm_agents.iter_mut() {
                        a.model = None;
                    }
                    s.llm.model = id;
                }
                announce_model(&state, &output_tx, mock, cfg);
                continue;
            }
            LlmInput::Infer {
                prompt,
                one_shot,
                agent_id,
            } => (prompt, one_shot, agent_id),
        };
        if one_shot {
            log::info!("YOU -> {}", prompt);
        } else {
            log::debug!("YOU (jam) -> {}", prompt);
        }

        let TurnContext {
            model,
            label,
            scope,
            mut snap,
        } = turn_context(&state.read(), agent_id);

        // No usable model (--mock, no key, unknown id) → canned mock turn.
        let left = backend::budget_left(cfg.token_budget, spent);
        let ready = match HttpBackend::for_model(&model, cfg, left) {
            Ok(_) if left == Some(0) => Err(BackendError::BudgetExhausted),
            other => other,
        };
        let mut backend = match ready {
            Ok(b) if !mock => b,
            Err(e @ BackendError::BudgetExhausted) if !mock => {
                fail_cloud_turn(&state, &output_tx, agent_id, one_shot, &e);
                continue;
            }
            _ => {
                mock::mock_turn(&state, &prompt, one_shot, agent_id, &output_tx);
                continue;
            }
        };

        // Set is_inferring early so the UI shows activity immediately.
        {
            let mut s = state.write();
            s.llm.is_inferring = true;
            if let Some(a) = agent_id.and_then(|id| s.llm_agents.iter_mut().find(|a| a.id == id)) {
                a.is_inferring = true;
            }
        }
        log::info!(
            "LLM: lane pipeline on {model} (agent={label}, one_shot={one_shot}, prompt {} chars)",
            prompt.len()
        );
        let t0 = Instant::now();
        let before_state = Box::new(state.read().clone());

        // Deliver hints other agents queued for this one, then clear them.
        if let Some(aid) = agent_id
            && let Some(a) = state.write().llm_agents.iter_mut().find(|a| a.id == aid)
        {
            for hint in a.pending_hints.drain(..) {
                snap.llm
                    .user_instructions
                    .push_str(&format!("\n[hint from another agent] {hint}"));
            }
        }
        let speaking = matches!(
            snap.llm.conversation_mode,
            ConversationMode::Mc | ConversationMode::Dj
        );

        let mut lanes_ran = 0usize;
        let mut turn_mc_line: Option<String> = None;
        // Per-lane write-back: apply ONLY the lane's emitted JSON to live
        // state as soon as it lands, so the audio thread hears each lane
        // immediately and edits the user made while the pipeline was in
        // flight are not clobbered by a stale snapshot.
        let state_for_writeback = state.clone();
        let write_lane_back = move |update: &serde_json::Value, scope: &[String]| {
            let mut s = state_for_writeback.write();
            let cur = s.clone();
            *s = crate::state::apply_llm_update(cur, update, scope);
        };
        let progress = |event| {
            // Remember the first line a lane wrote for the voice.
            if let pipeline::PipelineEvent::LaneApplied { update, .. } = &event
                && turn_mc_line.is_none()
            {
                turn_mc_line = update["mc_line"].as_str().map(str::to_string);
            }
            pipeline_events::handle_pipeline_event(
                event,
                &state,
                &output_tx,
                agent_id,
                &label,
                !one_shot,
                &mut lanes_ran,
            )
        };
        // is_jam = !one_shot; Some(&state) = live re-check that skips lanes
        // whose module was removed.  Per-lane write-back already commits
        // everything, so the returned state is dropped.
        let _ = pipeline::run_pipeline(
            snap,
            &prompt,
            &mut backend,
            &scope,
            !one_shot,
            Some(&state),
            progress,
            write_lane_back,
        );

        if lanes_ran > 0 {
            // A line the model wrote this turn wins; otherwise jungle's
            // canned calls keep their own cooldown.
            let written = turn_mc_line.filter(|_| speaking).and_then(|line| {
                let s = state.read();
                jungle_mc::wired_tts(&s, agent_id.unwrap_or(0)).map(|tts| (line, tts.clone()))
            });
            let canned = written.is_none();
            let call = written.or_else(|| {
                jungle_mc::next_call(
                    &state.read(),
                    agent_id,
                    last_mc_call.map(|at| at.elapsed().as_secs_f32()),
                    mc_call_index,
                )
            });
            if let Some((line, voice)) = call {
                if canned {
                    last_mc_call = Some(Instant::now());
                }
                mc_call_index = mc_call_index.wrapping_add(1);
                speak_tts(&line, &voice, &tts_tx);
                let _ = output_tx.try_send(LlmOutput {
                    text: format!("[MC] {line}"),
                    agent_id,
                    ..LlmOutput::default()
                });
            }
        }

        spent += backend.usage.total();
        {
            let mut s = state.write();
            // Belt-and-braces: PipelineDone clears `pipeline_progress`, but an
            // early return without it would leave the progress bars stuck.
            s.llm.is_inferring = false;
            s.llm.pipeline_progress = None;
            if let Some(a) = agent_id.and_then(|id| s.llm_agents.iter_mut().find(|a| a.id == id)) {
                a.is_inferring = false;
                a.pipeline_progress = None;
            }
            s.llm.tokens_used = spent;
            s.llm.prompt_tokens = backend.usage.input as usize;
            s.llm.completion_tokens = backend.usage.output as usize;
            // A turn that applied nothing because the provider failed feeds
            // the jam back-off; any applied lane resets it.
            s.llm.call_failures = match (&backend.fatal, lanes_ran) {
                (Some(_), 0) => s.llm.call_failures.saturating_add(1),
                _ => 0,
            };
        }
        if let Some(e) = &backend.fatal {
            log::error!("LLM: {e}");
            let _ = output_tx.try_send(LlmOutput {
                text: format!("LLM error: {e}"),
                agent_id,
                ..LlmOutput::default()
            });
        }
        let _ = output_tx.try_send(LlmOutput {
            text: format!(
                "[pipeline: {} lanes applied in {:.1}s]",
                lanes_ran,
                t0.elapsed().as_secs_f32()
            ),
            agent_id,
            before_state: Some(before_state),
            ..LlmOutput::default()
        });
        // Jam hand-off: the UI re-fires the next turn (paced, with back-off)
        // when it sees this.
        if !one_shot {
            let _ = output_tx.try_send(LlmOutput {
                text: "[jam_cycle_done]".to_string(),
                is_jam: true,
                ..LlmOutput::default()
            });
        }
    }

    log::info!("LLM thread exiting");
}
