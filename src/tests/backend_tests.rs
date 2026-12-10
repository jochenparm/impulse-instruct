// ─── tests/backend_tests.rs ───────────────────────────────────────────────────
// Pure request / reply helpers of the cloud backend (src/llm/backend.rs) and
// the provider / model helpers in src/config.rs.  No network.

use crate::config::{
    Config, ProviderKind, allowed_model, model_short, parse_config, provider_for, resolve_model,
    usable_models,
};
use crate::llm::backend::{
    BackendError, Usage, budget_left, build_body, classify_status, endpoint, merge_extra,
    parse_reply, retry_delay_ms,
};
use serde_json::json;

fn cfg() -> Config {
    parse_config(None)
}

// ─── model ids ────────────────────────────────────────────────────────────────

#[test]
fn provider_for_splits_provider_and_model() {
    let cfg = cfg();
    let (provider, model) = provider_for(&cfg, "anthropic:claude-haiku-5-5").unwrap();
    assert_eq!(provider.kind, ProviderKind::Anthropic);
    assert_eq!(provider.key_env, "ANTHROPIC_API_KEY");
    assert_eq!(model, "claude-haiku-5-5");
}

#[test]
fn provider_for_rejects_unknown_provider_gguf_path_and_empty_model() {
    let cfg = cfg();
    assert!(provider_for(&cfg, "nope:some-model").is_none());
    assert!(provider_for(&cfg, "models/gemma-4-E4B-it-Q4_K_M.gguf").is_none());
    assert!(provider_for(&cfg, "anthropic:").is_none());
    assert!(provider_for(&cfg, "").is_none());
}

#[test]
fn usable_models_need_their_provider_key() {
    let cfg = cfg();
    assert!(usable_models(&cfg, |_| false).is_empty());
    let openai_only = usable_models(&cfg, |key| key == "OPENAI_API_KEY");
    assert!(!openai_only.is_empty());
    assert!(openai_only.iter().all(|id| id.starts_with("openai:")));
}

#[test]
fn resolve_model_keeps_provider_ids_and_replaces_legacy_paths() {
    let cfg = cfg();
    let usable = vec!["openai:gpt-x".to_string()];
    // A provider id stays even when it is not in the offered list.
    assert_eq!(
        resolve_model(&cfg, "anthropic:custom", &usable),
        "anthropic:custom"
    );
    assert_eq!(
        resolve_model(&cfg, "models/old.gguf", &usable),
        "openai:gpt-x"
    );
    assert_eq!(resolve_model(&cfg, "", &usable), "openai:gpt-x");
    // No key anywhere: fall back to the first configured model.
    assert_eq!(
        resolve_model(&cfg, "models/old.gguf", &[]),
        cfg.models[0].id
    );
}

#[test]
fn allowed_model_only_passes_exact_usable_ids() {
    let usable = vec!["openai:gpt-x".to_string()];
    assert_eq!(
        allowed_model(&usable, Some("openai:gpt-x")).as_deref(),
        Some("openai:gpt-x")
    );
    assert_eq!(allowed_model(&usable, Some("gemma")), None);
    assert_eq!(
        allowed_model(&usable, Some("anthropic:claude-opus-5-5")),
        None
    );
    assert_eq!(allowed_model(&usable, None), None);
}

#[test]
fn model_short_strips_the_provider_and_keeps_dots() {
    assert_eq!(model_short("openai:gpt-6.2-astra"), "gpt-6.2-astra");
    assert_eq!(model_short("no-prefix"), "no-prefix");
}

#[test]
fn old_config_file_inherits_default_providers_and_models() {
    let cfg = parse_config(Some(r#"{ "startup_prompts": ["only this"] }"#));
    assert_eq!(cfg.startup_prompts, vec!["only this".to_string()]);
    assert!(!cfg.providers.is_empty());
    assert!(!cfg.models.is_empty());
    assert!(cfg.token_budget > 0);
}

#[test]
fn malformed_config_falls_back_to_embedded_defaults() {
    for bad in [
        "not json",
        "[1,2]",
        r#"{ "providers": [{ "name": "x", "kind": "bogus" }] }"#,
    ] {
        assert!(!parse_config(Some(bad)).providers.is_empty(), "{bad}");
    }
}

// ─── request bodies ───────────────────────────────────────────────────────────

#[test]
fn endpoints_per_wire_format() {
    assert_eq!(
        endpoint(ProviderKind::Openai, "https://api.openai.com/v1/"),
        "https://api.openai.com/v1/chat/completions"
    );
    assert_eq!(
        endpoint(ProviderKind::Anthropic, "https://api.anthropic.com/v1"),
        "https://api.anthropic.com/v1/messages"
    );
}

#[test]
fn merge_extra_deep_merges_and_null_deletes() {
    let mut base = json!({ "a": 1, "nested": { "keep": true, "drop": 1 }, "gone": 2 });
    merge_extra(
        &mut base,
        &json!({ "nested": { "drop": null, "add": "x" }, "gone": null, "b": 3 }),
    );
    assert_eq!(
        base,
        json!({ "a": 1, "nested": { "keep": true, "add": "x" }, "b": 3 })
    );
    // A non-object extra (the default `null`) changes nothing.
    merge_extra(&mut base, &json!(null));
    assert_eq!(base["a"], 1);
}

#[test]
fn anthropic_body_has_top_level_system_schema_and_no_sampling_keys() {
    let schema = json!({ "type": "object", "required": ["bpm"] });
    let body = build_body(
        ProviderKind::Anthropic,
        "claude-haiku-5-5",
        "SYSTEM",
        "USER",
        &schema,
        &json!({ "output_config": { "effort": "low" } }),
    );
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert!(body["max_tokens"].as_u64().unwrap() > 0);
    let system = body["system"].as_str().unwrap();
    assert!(system.starts_with("SYSTEM"));
    assert!(
        system.contains(r#""required":["bpm"]"#),
        "schema embedded: {system}"
    );
    assert_eq!(
        body["messages"],
        json!([{ "role": "user", "content": "USER" }])
    );
    assert_eq!(body["output_config"]["effort"], "low");
    for key in ["temperature", "top_p", "top_k", "seed", "thinking"] {
        assert!(body.get(key).is_none(), "{key} must not be sent");
    }
}

#[test]
fn openai_body_is_minimal_and_extra_is_merged() {
    let body = build_body(
        ProviderKind::Openai,
        "gpt-x",
        "SYSTEM",
        "USER",
        &json!({ "type": "object" }),
        &json!({ "reasoning_effort": "low" }),
    );
    assert_eq!(body["model"], "gpt-x");
    assert_eq!(body["messages"][0]["role"], "system");
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("OUTPUT SCHEMA")
    );
    assert_eq!(
        body["messages"][1],
        json!({ "role": "user", "content": "USER" })
    );
    assert_eq!(body["reasoning_effort"], "low");
    for key in [
        "temperature",
        "top_p",
        "top_k",
        "seed",
        "max_tokens",
        "cache_prompt",
    ] {
        assert!(body.get(key).is_none(), "{key} must not be sent");
    }
}

// ─── replies ──────────────────────────────────────────────────────────────────

#[test]
fn anthropic_reply_skips_thinking_blocks_and_counts_cache_tokens() {
    let reply = json!({
        "stop_reason": "end_turn",
        "content": [
            { "type": "thinking", "thinking": "" },
            { "type": "text", "text": "{\"bpm\":" },
            { "type": "text", "text": "140}" }
        ],
        "usage": {
            "input_tokens": 100, "cache_creation_input_tokens": 20,
            "cache_read_input_tokens": 3, "output_tokens": 40
        }
    });
    let (usage, text) = parse_reply(ProviderKind::Anthropic, &reply);
    assert_eq!(
        usage,
        Usage {
            input: 123,
            output: 40
        }
    );
    assert_eq!(text.unwrap(), "{\"bpm\":140}");
}

#[test]
fn anthropic_refusal_and_max_tokens_are_errors_that_still_bill() {
    for (stop, want) in [
        ("refusal", BackendError::Refusal),
        ("max_tokens", BackendError::MaxTokens),
    ] {
        let reply = json!({
            "stop_reason": stop,
            "content": [{ "type": "text", "text": "{\"partial\":" }],
            "usage": { "input_tokens": 10, "output_tokens": 16000 }
        });
        let (usage, text) = parse_reply(ProviderKind::Anthropic, &reply);
        assert_eq!(usage.total(), 16010);
        assert_eq!(text.unwrap_err(), want);
    }
}

#[test]
fn openai_reply_reads_choice_usage_and_stop_conditions() {
    let ok = json!({
        "choices": [{ "finish_reason": "stop", "message": { "content": "{\"bpm\":140}", "refusal": null } }],
        "usage": { "prompt_tokens": 50, "completion_tokens": 7, "total_tokens": 57 }
    });
    let (usage, text) = parse_reply(ProviderKind::Openai, &ok);
    assert_eq!(
        usage,
        Usage {
            input: 50,
            output: 7
        }
    );
    assert_eq!(text.unwrap(), "{\"bpm\":140}");

    let cases = [
        (
            json!({ "finish_reason": "length", "message": { "content": "{" } }),
            BackendError::MaxTokens,
        ),
        (
            json!({ "finish_reason": "content_filter", "message": { "content": "" } }),
            BackendError::Refusal,
        ),
        (
            json!({ "finish_reason": "stop", "message": { "content": null, "refusal": "no" } }),
            BackendError::Refusal,
        ),
        (
            json!({ "finish_reason": "stop", "message": { "content": "  " } }),
            BackendError::Empty,
        ),
    ];
    for (choice, want) in cases {
        let (_, text) = parse_reply(ProviderKind::Openai, &json!({ "choices": [choice] }));
        assert_eq!(text.unwrap_err(), want);
    }
}

#[test]
fn empty_or_malformed_reply_is_an_error_not_a_panic() {
    for kind in [ProviderKind::Openai, ProviderKind::Anthropic] {
        let (usage, text) = parse_reply(kind, &json!({}));
        assert_eq!(usage, Usage::default());
        assert_eq!(text.unwrap_err(), BackendError::Empty);
    }
}

// ─── errors, retry, budget ────────────────────────────────────────────────────

#[test]
fn classify_status_maps_auth_rate_limit_and_overload() {
    // Pretty-printed error bodies collapse to one readable line.
    assert_eq!(
        classify_status(
            401,
            None,
            "{\n  \"error\": {\n    \"message\": \"bad key\" } }"
        ),
        BackendError::Auth(401, r#"{ "error": { "message": "bad key" } }"#.to_string())
    );
    assert!(matches!(
        classify_status(401, None, "bad key"),
        BackendError::Auth(401, _)
    ));
    assert!(matches!(
        classify_status(404, None, "no such model"),
        BackendError::Auth(404, _)
    ));
    assert_eq!(
        classify_status(429, Some(7), "slow down"),
        BackendError::RateLimited(Some(7))
    );
    assert!(matches!(
        classify_status(529, None, ""),
        BackendError::Transient(_)
    ));
    assert!(matches!(
        classify_status(400, None, "bad field"),
        BackendError::Http(400, _)
    ));
    // Out of credit arrives as 429 but will not clear by waiting.
    for body in [
        r#"{"error":{"code":"insufficient_quota"}}"#,
        "enforced_spend_limit_reached",
    ] {
        assert!(matches!(
            classify_status(429, Some(1), body),
            BackendError::Auth(429, _)
        ));
    }
}

#[test]
fn retry_delay_honours_and_caps_retry_after() {
    assert_eq!(
        retry_delay_ms(&BackendError::RateLimited(Some(3))),
        Some(3000)
    );
    assert_eq!(
        retry_delay_ms(&BackendError::RateLimited(Some(600))),
        Some(20_000)
    );
    assert_eq!(retry_delay_ms(&BackendError::RateLimited(None)), Some(2000));
    assert_eq!(
        retry_delay_ms(&BackendError::Transient("x".into())),
        Some(2000)
    );
    for no_retry in [
        BackendError::Auth(401, String::new()),
        BackendError::BudgetExhausted,
        BackendError::Refusal,
        BackendError::MaxTokens,
    ] {
        assert_eq!(retry_delay_ms(&no_retry), None, "{no_retry}");
    }
}

#[test]
fn only_garbled_or_empty_replies_are_worth_a_second_paid_call() {
    assert!(BackendError::NonJson("x".into()).worth_retry());
    assert!(BackendError::Empty.worth_retry());
    for no in [
        BackendError::MaxTokens,
        BackendError::Refusal,
        BackendError::Auth(401, String::new()),
        BackendError::RateLimited(None),
        BackendError::BudgetExhausted,
    ] {
        assert!(!no.worth_retry(), "{no}");
    }
}

#[test]
fn budget_left_zero_budget_means_unlimited() {
    assert_eq!(budget_left(0, 1_000_000), None);
    assert_eq!(budget_left(1000, 400), Some(600));
    assert_eq!(budget_left(1000, 5000), Some(0));
}

#[test]
fn missing_key_error_names_the_variable() {
    let err = BackendError::MissingKey("OPENAI_API_KEY".into());
    assert!(err.to_string().contains("OPENAI_API_KEY"));
}
