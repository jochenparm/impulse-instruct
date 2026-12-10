// ─── llm/mod.rs ──────────────────────────────────────────────────────────────
// LLM inference thread: runs the lane pipeline against a cloud model (or a
// local llama-server) and talks to the UI via crossbeam channels.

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
pub mod pipeline_pool;
pub mod planner;
pub mod planner_heuristic;
pub mod planner_jam;
pub mod prompt_summary;
pub mod schema;
pub mod styles;
pub mod vram;
pub use mock::mock_response;
use mock::run_mock_loop;
pub use schema::param_json_schema;

use crossbeam_channel::{Receiver, Sender};
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::Instant;

use crate::state::{AppState, ConversationMode};

pub mod backend;
pub mod types;

/// A cloud turn that could not start: count it for the jam back-off, tell
/// the user, and keep the jam loop's hand-off alive so the UI schedules the
/// next attempt (with back-off) instead of the 500 ms heartbeat.
fn fail_cloud_turn(
    state: &Arc<RwLock<AppState>>,
    tx: &Sender<LlmOutput>,
    agent_id: Option<u32>,
    one_shot: bool,
    err: &backend::BackendError,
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
pub use types::{LlmAction, LlmBackend, LlmInput, LlmOutput, SamplingParams};

pub use json_repair::extract_llm_actions;

pub mod server_pool;
pub use server_pool::{LLAMA_BASE_PORT, LlamaServerBackend, LlamaServerPool};

pub fn run_llm_loop(
    state: Arc<RwLock<AppState>>,
    input_rx: Receiver<LlmInput>,
    output_tx: Sender<LlmOutput>,
    mock: bool,
    tts_tx: crate::audio::TtsSink,
) {
    if mock {
        {
            let mut s = state.write();
            s.llm.is_mock = true;
            s.llm.llm_initializing = false;
        }
        log::warn!("Mock mode enabled via --mock flag. No real inference.");
        let _ = output_tx.try_send(LlmOutput {
            text: "[ Mock mode — pass --mock to confirm, or add model + server ]".to_string(),
            ..LlmOutput::default()
        });
        run_mock_loop(state, input_rx, output_tx);
        return;
    }

    let cfg = crate::config::get();
    // Session token spend.  Owned by this thread because AppState is rolled
    // back by undo / reset / project load; `llm.tokens_used` only mirrors it.
    let mut spent: u64 = 0;
    let model_path = state.read().llm.model.clone();
    let ctx_size = state.read().llm.context_max;
    let mut pool = LlamaServerPool::new(LLAMA_BASE_PORT, ctx_size);
    // A cloud model needs no local server; anything else goes through the pool.
    let cloud_start = backend::HttpBackend::for_model(&model_path, cfg, None).map(|_| ());
    if cloud_start.is_err() {
        let _ = pool.acquire(&model_path);
    }

    if cloud_start.is_err() && !pool.is_any_live() {
        {
            let mut s = state.write();
            s.llm.is_mock = true;
            s.llm.model_missing = true;
            s.llm.llm_initializing = false;
        }
        let reason = match cloud_start {
            Err(e @ backend::BackendError::MissingKey(_)) => e.to_string(),
            _ => format!("no model available for '{model_path}'"),
        };
        log::error!("{reason} — running in mock mode");
        let _ = output_tx.try_send(LlmOutput {
            text: format!("[ {reason} — mock mode: synth works, prompts get canned responses ]"),
            ..LlmOutput::default()
        });
        run_mock_loop(state, input_rx, output_tx);
        return;
    }

    {
        let mut s = state.write();
        s.llm.is_mock = false;
        s.llm.llm_initializing = false;
    }
    log::info!("LLM thread started — server live: {}", model_path);
    let _ = output_tx.try_send(LlmOutput {
        text: format!("[ Model loaded: {} ]", model_path),
        ..LlmOutput::default()
    });

    let mut last_mc_call: Option<Instant> = None;
    let mut mc_call_index = 0usize;
    while let Ok(input) = input_rx.recv() {
        match &input {
            LlmInput::SwitchModel(new_path) => {
                let new_path = new_path.clone();
                if crate::config::provider_for(cfg, &new_path).is_some() {
                    let ready = backend::HttpBackend::for_model(&new_path, cfg, None).map(|_| ());
                    let status = match &ready {
                        Ok(()) => format!("[ Model: {new_path} ]"),
                        Err(e) => format!("[ {e} ]"),
                    };
                    pool.shutdown_all_except(&new_path);
                    {
                        let mut s = state.write();
                        for a in s.llm_agents.iter_mut() {
                            a.model = None;
                        }
                        s.llm.model = new_path;
                        s.llm.is_mock = ready.is_err();
                        s.llm.llm_initializing = false;
                        s.llm.last_response = status.clone();
                    }
                    let _ = output_tx.try_send(LlmOutput {
                        text: status,
                        ..LlmOutput::default()
                    });
                    continue;
                }
                let old_path = state.read().llm.model.clone();
                log::info!("LLM: switching global model {} -> {}", old_path, new_path);

                // Console acts as master switch: reset every agent override
                // to None so they all inherit the new global on next infer,
                // and unconditionally GC every server in the pool that
                // isn't the new global.  Using shutdown_all_except (instead
                // of per-agent release) makes this robust against the UI's
                // optimistic agent reset — the pool ends up in a clean
                // state regardless of when agent.model flipped to None.
                {
                    let mut s = state.write();
                    for a in s.llm_agents.iter_mut() {
                        a.model = None;
                    }
                }
                pool.shutdown_all_except(&new_path);

                state.write().llm.model = new_path.clone();
                state.write().llm.context_used = 0;
                let live = pool.acquire(&new_path).is_ok() && pool.is_any_live();
                {
                    let mut s = state.write();
                    s.llm.is_mock = !live;
                    s.llm.llm_initializing = false;
                }
                if live {
                    crate::state::save_model_setting(&new_path);
                }
                let status = if live {
                    format!("[ Model loaded: {} ]", new_path)
                } else {
                    format!("[ Model not found: {} — check path and restart ]", new_path)
                };
                state.write().llm.last_response = status.clone();
                let _ = output_tx.try_send(LlmOutput {
                    text: status,
                    ..LlmOutput::default()
                });
                continue;
            }
            LlmInput::SwitchAgentModel {
                agent_id,
                old_path,
                new_path,
            } => {
                let agent_id = *agent_id;
                let old_path = old_path.clone();
                let new_path = new_path.clone();
                // UI already optimistically wrote `new_path` to state; we
                // just need to keep the pool ref counts in sync with the
                // diff carried by the message.  Defensively make sure
                // state actually reflects `new_path` in case the LLM
                // thread is processing this turn before any UI frame.
                {
                    let mut s = state.write();
                    if let Some(a) = s.llm_agents.iter_mut().find(|a| a.id == agent_id) {
                        a.model = new_path.clone();
                    } else {
                        log::warn!("LLM: SwitchAgentModel for unknown agent_id={}", agent_id);
                        continue;
                    }
                }
                if old_path == new_path {
                    continue;
                }
                log::info!(
                    "LLM: agent {} model {:?} -> {:?}",
                    agent_id,
                    old_path,
                    new_path
                );
                if let Some(old) = old_path {
                    pool.release(&old);
                }
                if let Some(new) = new_path
                    && crate::config::provider_for(cfg, &new).is_none()
                    && let Err(e) = pool.acquire(&new)
                {
                    log::error!("LLM: agent {} acquire({}) failed: {}", agent_id, new, e);
                }
                continue;
            }
            LlmInput::ResetContext => {
                let model_path = state.read().llm.model.clone();
                log::info!("LLM: resetting context (restart with same model)");
                pool.shutdown_model(&model_path);
                state.write().llm.context_used = 0;
                let live = pool.acquire(&model_path).is_ok() && pool.is_any_live();
                {
                    let mut s = state.write();
                    s.llm.is_mock = !live;
                    s.llm.llm_initializing = false;
                }
                let _ = output_tx.try_send(LlmOutput {
                    text: "[ Context reset ]".to_string(),
                    ..LlmOutput::default()
                });
                continue;
            }
            LlmInput::Infer { .. } => {}
        }

        let LlmInput::Infer {
            ref prompt,
            one_shot,
            agent_id,
        } = input
        else {
            continue;
        };

        if one_shot {
            log::info!("YOU -> {}", prompt);
        } else {
            log::debug!("YOU (jam) -> {}", prompt);
        }

        // Look up agent state; fall back to singleton for agent_id=None or not found.
        // Also capture per-agent overrides for the system prompt.
        #[allow(clippy::type_complexity)]
        let (
            agent_heat,
            agent_temp,
            agent_scope,
            agent_enable_thinking,
            agent_model,
            agent_conv_mode,
            agent_style,
            agent_custom_style,
            agent_instructions,
            agent_persona,
        ) = {
            let s = state.read();
            if let Some(aid) = agent_id {
                if let Some(a) = s.llm_agents.iter().find(|a| a.id == aid) {
                    let model = a.model.clone().unwrap_or_else(|| s.llm.model.clone());
                    (
                        a.heat,
                        a.temperature,
                        crate::state::scope_from_control_cables(&s.rack, aid),
                        a.enable_thinking,
                        model,
                        Some(a.conversation_mode.clone()),
                        Some(a.active_style.clone()),
                        Some(a.custom_style_text.clone()),
                        Some(a.user_instructions.clone()),
                        Some(a.persona_name.clone()),
                    )
                } else {
                    (
                        s.llm.heat,
                        s.llm.temperature,
                        vec![],
                        s.llm.enable_thinking,
                        s.llm.model.clone(),
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                }
            } else {
                (
                    s.llm.heat,
                    s.llm.temperature,
                    vec![],
                    s.llm.enable_thinking,
                    s.llm.model.clone(),
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            }
        };

        // Cloud model: one HTTPS backend for this turn, no local server.
        let mut cloud = None;
        if crate::config::provider_for(cfg, &agent_model).is_some() {
            let left = backend::budget_left(cfg.token_budget, spent);
            let ready = if left == Some(0) {
                Err(backend::BackendError::BudgetExhausted)
            } else {
                backend::HttpBackend::for_model(&agent_model, cfg, left)
            };
            match ready {
                Ok(b) => cloud = Some(b),
                Err(e) => {
                    fail_cloud_turn(&state, &output_tx, agent_id, one_shot, &e);
                    continue;
                }
            }
        }

        // Ensure a local model has a server in the pool (cloud turns need none).
        let infer_port = if cloud.is_some() {
            0
        } else {
            match pool.acquire(&agent_model) {
                Ok(port) => port,
                Err(e) => {
                    log::error!("Pool: cannot acquire server for {}: {}", agent_model, e);
                    let mut s = state.write();
                    s.llm.is_inferring = false;
                    if let Some(aid) = agent_id
                        && let Some(a) = s.llm_agents.iter_mut().find(|a| a.id == aid)
                    {
                        a.is_inferring = false;
                    }
                    let _ = output_tx.try_send(LlmOutput {
                        text: format!("[server error: {}]", e),
                        agent_id,
                        ..LlmOutput::default()
                    });
                    continue;
                }
            }
        };

        // Set is_inferring early so the UI shows activity immediately
        {
            let mut s = state.write();
            s.llm.is_inferring = true;
            if let Some(aid) = agent_id
                && let Some(a) = s.llm_agents.iter_mut().find(|a| a.id == aid)
            {
                a.is_inferring = true;
            }
        }

        let agent_label = agent_persona.clone().unwrap_or_else(|| "default".into());
        log::info!(
            "LLM: infer start (agent={}, one_shot={})",
            agent_label,
            one_shot
        );

        // Build sampling params up front — the pipeline branch needs them,
        // and the monolithic path would build identical params anyway.
        let sampling = {
            let s = state.read();
            let agent_seed = agent_id
                .and_then(|aid| s.llm_agents.iter().find(|a| a.id == aid))
                .map(|a| a.seed)
                .unwrap_or(s.llm.seed);
            SamplingParams {
                heat: agent_heat,
                temperature: agent_temp,
                top_k: s.llm.top_k,
                top_p: s.llm.top_p,
                min_p: s.llm.min_p,
                repeat_penalty: s.llm.repeat_penalty,
                frequency_penalty: s.llm.frequency_penalty,
                seed: agent_seed,
            }
        };

        // ── Lane pipeline ───────────────────────────────────────────────────
        // Every turn is a planner call plus one focused call per lane; the
        // pipeline drives its own state apply and UI logging.
        // Local reasoning models (Qwen, Gemma-thinking) need the /think or
        // /no_think chat-template directive, or they spend the whole token
        // budget inside <think> before any JSON appears.
        let think_tag = if agent_enable_thinking {
            "/think"
        } else {
            "/no_think"
        };
        let think_prompt = format!("{} {}", prompt, think_tag);

        {
            log::info!(
                "LLM: starting lane pipeline on port {} (prompt {} chars, {})",
                infer_port,
                think_prompt.len(),
                think_tag
            );
            let t0 = Instant::now();
            let before_state = Box::new(state.read().clone());

            // Apply agent overrides to the snapshot used as pipeline
            // input — these only affect prompt-building; final state
            // still lands in the real app state.
            let mut snap = state.read().clone();
            if let Some(m) = agent_conv_mode.clone() {
                snap.llm.conversation_mode = m;
            }
            if let Some(s) = agent_style.clone() {
                snap.llm.active_style = s;
            }
            if let Some(c) = agent_custom_style.clone() {
                snap.llm.custom_style_text = c;
            }
            if let Some(p) = agent_persona.clone() {
                snap.llm.persona_name = p;
            }
            if let Some(i) = agent_instructions.clone() {
                snap.llm.user_instructions = i;
            }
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
            snap.llm.heat = agent_heat;
            let speaking = matches!(
                snap.llm.conversation_mode,
                ConversationMode::Mc | ConversationMode::Dj
            );

            let mut lanes_ran = 0usize;
            let mut turn_mc_line: Option<String> = None;
            // Per-lane write-back: as soon as a lane applies, copy its
            // sequencer/synth/fx state into the shared app state so the
            // audio thread hears the change immediately instead of
            // waiting for every lane to finish.  Without this the
            // whole turn's worth of patterns switches on simultaneously
            // at the end, which feels blocky.
            let state_for_writeback = state.clone();
            // Apply ONLY the lane's emitted JSON to live state, not the
            // pipeline snapshot: copying whole sub-structs from a snapshot
            // frozen at pipeline start clobbered changes the user made
            // while the pipeline was in flight.
            let write_lane_back = move |update: &serde_json::Value, scope: &[String]| {
                let mut s = state_for_writeback.write();
                let cur = s.clone();
                *s = crate::state::apply_llm_update(cur, update, scope);
            };
            let state_for_progress = state.clone();
            let tx_for_cb = output_tx.clone();
            let label_for_cb = agent_label.clone();
            let progress = |event| {
                // Remember the first line a lane wrote for the voice.
                if let pipeline::PipelineEvent::LaneApplied { update, .. } = &event
                    && turn_mc_line.is_none()
                {
                    turn_mc_line = update["mc_line"].as_str().map(str::to_string);
                }
                pipeline_events::handle_pipeline_event(
                    event,
                    &state_for_progress,
                    &tx_for_cb,
                    agent_id,
                    &label_for_cb,
                    !one_shot,
                    &mut lanes_ran,
                )
            };
            // is_jam = !one_shot; Some(&state) = live re-check that skips lanes
            // whose module was removed.  Per-lane write-back already commits
            // everything, so the returned state is dropped.
            let _ = match cloud.as_mut() {
                // Cloud models take the bare prompt: /think is a llama chat-template directive.
                Some(b) => pipeline::run_pipeline(
                    snap,
                    prompt,
                    b,
                    &sampling,
                    &agent_scope,
                    !one_shot,
                    Some(&state),
                    progress,
                    write_lane_back,
                ),
                None => pipeline::run_pipeline_via_pool(
                    snap,
                    &think_prompt,
                    &mut pool,
                    infer_port,
                    &sampling,
                    &agent_scope,
                    !one_shot,
                    Some(&state),
                    progress,
                    write_lane_back,
                ),
            };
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
            // Clear inferring + progress flags now that the pipeline is done.
            // Belt-and-braces: PipelineDone clears `pipeline_progress`, but if
            // the pipeline ever returns early without emitting it the bars
            // would otherwise stick.
            {
                let mut s = state.write();
                s.llm.is_inferring = false;
                s.llm.pipeline_progress = None;
                if let Some(aid) = agent_id
                    && let Some(a) = s.llm_agents.iter_mut().find(|a| a.id == aid)
                {
                    a.is_inferring = false;
                    a.pipeline_progress = None;
                }
            }
            if let Some(b) = &cloud {
                spent += b.usage.total();
                {
                    let mut s = state.write();
                    s.llm.tokens_used = spent;
                    s.llm.prompt_tokens = b.usage.input as usize;
                    s.llm.completion_tokens = b.usage.output as usize;
                    // A turn that applied nothing because the provider failed
                    // feeds the jam back-off; any applied lane resets it.
                    s.llm.call_failures = match (&b.fatal, lanes_ran) {
                        (Some(_), 0) => s.llm.call_failures.saturating_add(1),
                        _ => 0,
                    };
                }
                if let Some(e) = &b.fatal {
                    log::error!("LLM: {e}");
                    let _ = output_tx.try_send(LlmOutput {
                        text: format!("LLM error: {e}"),
                        agent_id,
                        ..LlmOutput::default()
                    });
                }
            }
            let elapsed = t0.elapsed().as_secs_f32();
            let _ = output_tx.try_send(LlmOutput {
                text: format!("[pipeline: {} lanes applied in {:.1}s]", lanes_ran, elapsed),
                agent_id,
                before_state: Some(before_state),
                ..LlmOutput::default()
            });
            // Jam loop hand-off: jam cycles (one_shot=false) need the
            // `[jam_cycle_done]` signal so `drain_llm_outputs` re-fires
            // the next turn on the round-robin agent.  The monolithic
            // path sends this at the bottom of the loop; our `continue`
            // above skips that path, so we mirror it here.  One-shot
            // user prompts never need this (they're not in a jam).
            if !one_shot {
                let _ = output_tx.try_send(LlmOutput {
                    text: "[jam_cycle_done]".to_string(),
                    is_jam: true,
                    ..LlmOutput::default()
                });
            }
            // Release the per-inference acquire (paired with the acquire at
            // `pool.acquire(&agent_model)` above).  Without this, the pool's
            // ref_count grows on every inference and servers never unload —
            // so model switches never reclaim VRAM.
        }
        if cloud.is_none() {
            pool.release(&agent_model);
        }
    }

    log::info!("LLM thread exiting");
}

pub mod tts;
pub mod tts_effects;
pub mod tts_service;
pub use tts::speak_tts;
