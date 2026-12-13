// ─── tests/backend_tests.rs ───────────────────────────────────────────────────
// Pure helpers of the cloud backend (src/llm/backend.rs) and the provider,
// model, role and price helpers in src/config.rs.  No network.  The wire
// formats are in chat_wire_tests.rs.

use crate::config::Price;
use crate::config::{
    Config, ProviderKind, allowed_model, model_short, parse_config, provider_for, resolve_model,
    usable_models,
};
use crate::llm::backend::{
    BackendError, Usage, classify_status, endpoint, merge_extra, retry_delay_ms, within_budget,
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
    let cfg = parse_config(Some(r#"{ "tts_voices": ["only this"] }"#));
    assert_eq!(cfg.tts_voices, vec!["only this".to_string()]);
    assert!(!cfg.providers.is_empty());
    assert!(!cfg.models.is_empty());
    assert!(cfg.budget_usd > 0.0);
    assert_eq!(cfg.jam_min_section_seconds, 30);
}

#[test]
fn jam_minimum_accepts_whole_seconds() {
    let seconds = |value: &str| {
        let cfg = parse_config(Some(&format!(
            r#"{{"jam_min_section_seconds":{value},"budget_usd":0.10}}"#
        )));
        assert_eq!(cfg.budget_usd, 0.10);
        cfg.jam_min_section_seconds
    };
    assert_eq!(seconds("8"), 8);
    for bad in ["-1", "3.5", "65536", "null"] {
        assert_eq!(seconds(bad), 30, "{bad}");
    }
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
        "https://api.openai.com/v1/responses"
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
        BackendError::Http(400, String::new()),
    ] {
        assert_eq!(retry_delay_ms(&no_retry), None, "{no_retry}");
    }
}

#[test]
fn missing_key_error_names_the_variable() {
    let err = BackendError::MissingKey("OPENAI_API_KEY".into());
    assert!(err.to_string().contains("OPENAI_API_KEY"));
}

// ─── money ────────────────────────────────────────────────────────────────────

#[test]
fn tokens_times_price_is_millionths_of_a_dollar() {
    let usage = Usage {
        input: 12_000,
        output: 800,
    };
    let price = Price {
        input: 1.0,
        output: 5.0,
    };
    // 12,000 tokens at 1 $/M = 0.012 $; 800 at 5 $/M = 0.004 $.
    assert_eq!(usage.micro_usd(Some(price)), 16_000);
    assert_eq!(usage.micro_usd(None), 0, "an unpriced model counts as free");
    assert_eq!(Usage::default().micro_usd(Some(price)), 0);
}

#[test]
fn the_spending_limit_stops_at_the_limit_and_zero_means_none() {
    assert!(within_budget(2.0, 0.0));
    assert!(within_budget(2.0, 1.999));
    assert!(!within_budget(2.0, 2.0));
    assert!(!within_budget(2.0, 7.5));
    assert!(within_budget(0.0, 1_000_000.0));
}

#[test]
fn shipped_models_are_priced_and_the_roles_name_shipped_models() {
    let cfg = cfg();
    assert!(
        cfg.models
            .iter()
            .all(|m| m.price.is_some_and(|p| p.input > 0.0 && p.output > 0.0))
    );
    for role in [&cfg.roles.producer, &cfg.roles.player] {
        assert!(cfg.models.iter().any(|m| &m.id == role), "{role}");
    }
    // The player is the cheaper of the two.
    let price = |id: &str| crate::config::price_of(&cfg, id).unwrap().output;
    assert!(price(&cfg.roles.player) < price(&cfg.roles.producer));
}

#[test]
fn a_role_without_a_usable_model_falls_back_to_the_first_usable_one() {
    let cfg = cfg();
    let usable = vec!["openai:gpt-6-luna".to_string()];
    assert_eq!(
        crate::config::role_model(&cfg, "openai:gpt-6.1-terra", &usable),
        "openai:gpt-6.1-terra",
        "a configured id is kept even when its key is absent: the turn then says so"
    );
    assert_eq!(
        crate::config::role_model(&cfg, "", &usable),
        "openai:gpt-6-luna"
    );
    assert_eq!(
        crate::config::role_model(&cfg, "nonsense", &usable),
        "openai:gpt-6-luna"
    );
}
