// ─── tests/chat_wire_tests.rs ─────────────────────────────────────────────────
// The two wire formats of a tool-calling conversation (src/llm/chat.rs):
// request bodies and reply parsing against fixtures.  No network.  The
// OpenAI fixtures follow what the live check in tool_schema_tests.rs saw.

use crate::config::ProviderKind::{Anthropic, Openai};
use crate::llm::chat::{
    Item, Request, Stop, ToolCall, ToolDef, ToolResult, build_body, parse_reply,
};
use serde_json::{Value, json};

fn tools() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "set_tempo".into(),
        description: "Set the tempo.".into(),
        parameters: json!({
            "type": "object",
            "properties": { "bpm": { "type": "number" }, "note": { "type": ["string", "null"] } },
            "required": ["bpm"],
        }),
    }]
}

fn request<'a>(tools: &'a [ToolDef], items: &'a [Item]) -> Request<'a> {
    Request {
        system: "You are the Producer.",
        tools,
        items,
        max_output_tokens: 900,
    }
}

fn result(call_id: &str, ok: bool, content: &str) -> ToolResult {
    ToolResult {
        call_id: call_id.into(),
        ok,
        content: content.into(),
    }
}

// ─── OpenAI Responses ─────────────────────────────────────────────────────────

#[test]
fn openai_body_is_stateless_with_strict_tools_and_the_models_extra_fields() {
    let tools = tools();
    let items = [Item::User("Slower, please.".into())];
    let extra = json!({ "reasoning": { "effort": "low" } });
    let body = build_body(Openai, "gpt-6-luna", &request(&tools, &items), &extra);
    assert_eq!(body["model"], "gpt-6-luna");
    assert_eq!(body["instructions"], "You are the Producer.");
    assert_eq!(
        body["input"],
        json!([{ "role": "user", "content": "Slower, please." }])
    );
    assert_eq!(body["max_output_tokens"], 900);
    assert_eq!(body["store"], false);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["reasoning"]["effort"], "low");
    let tool = &body["tools"][0];
    assert_eq!(tool["type"], "function");
    assert_eq!(tool["name"], "set_tempo");
    assert_eq!(tool["strict"], true);
    // Strict mode: closed object, every property required.
    assert_eq!(tool["parameters"]["additionalProperties"], false);
    assert_eq!(tool["parameters"]["required"], json!(["bpm", "note"]));
    assert!(body.get("temperature").is_none() && body.get("messages").is_none());
}

fn openai_tool_reply() -> Value {
    json!({
        "status": "completed",
        "output": [
            { "type": "reasoning", "id": "rs_1", "encrypted_content": "opaque" },
            { "type": "function_call", "id": "fc_1", "call_id": "call_a", "name": "set_tempo",
              "arguments": "{\"bpm\":96,\"note\":null}", "status": "completed" },
            { "type": "function_call", "id": "fc_2", "call_id": "call_b", "name": "play",
              "arguments": "{}", "status": "completed" }
        ],
        "usage": { "input_tokens": 640, "output_tokens": 55,
                   "input_tokens_details": { "cached_tokens": 0 } }
    })
}

#[test]
fn openai_reply_yields_calls_in_order_with_parsed_arguments() {
    let (usage, reply) = parse_reply(Openai, &openai_tool_reply());
    assert_eq!((usage.input, usage.output), (640, 55));
    assert_eq!(reply.stop, Stop::ToolUse);
    assert_eq!(reply.text, "");
    assert_eq!(
        reply.calls,
        vec![
            ToolCall {
                id: "call_a".into(),
                name: "set_tempo".into(),
                args: json!({ "bpm": 96, "note": null })
            },
            ToolCall {
                id: "call_b".into(),
                name: "play".into(),
                args: json!({})
            },
        ]
    );
    assert_eq!(
        reply.raw.as_array().unwrap().len(),
        3,
        "reasoning item kept for replay"
    );
}

#[test]
fn openai_next_round_replays_the_output_then_one_result_per_call() {
    let tools = tools();
    let (_, reply) = parse_reply(Openai, &openai_tool_reply());
    let items = [
        Item::User("Slower, please.".into()),
        Item::Assistant(reply.raw.clone()),
        Item::Results(vec![
            result("call_a", true, "{\"ok\":true}"),
            result("call_b", false, "{\"ok\":false,\"reason\":\"locked\"}"),
        ]),
    ];
    let body = build_body(Openai, "m", &request(&tools, &items), &Value::Null);
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 6);
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[1]["type"], "reasoning");
    assert_eq!(input[1]["encrypted_content"], "opaque");
    assert_eq!(input[2]["call_id"], "call_a");
    assert_eq!(input[3]["call_id"], "call_b");
    assert_eq!(
        input[4],
        json!({ "type": "function_call_output", "call_id": "call_a", "output": "{\"ok\":true}" })
    );
    assert_eq!(input[5]["call_id"], "call_b");
    assert_eq!(input[5]["output"], "{\"ok\":false,\"reason\":\"locked\"}");
}

#[test]
fn openai_reply_reads_text_cut_offs_refusals_and_garbled_arguments() {
    let text = json!({
        "status": "completed",
        "output": [{ "type": "message", "role": "assistant", "content": [
            { "type": "output_text", "text": "Done: " }, { "type": "output_text", "text": "96 BPM." }
        ]}],
        "usage": { "input_tokens": 10, "output_tokens": 4 }
    });
    let (_, reply) = parse_reply(Openai, &text);
    assert_eq!(
        (reply.stop, reply.text.as_str()),
        (Stop::End, "Done: 96 BPM.")
    );
    assert!(reply.calls.is_empty());

    let mut cut = openai_tool_reply();
    cut["status"] = json!("incomplete");
    cut["incomplete_details"] = json!({ "reason": "max_output_tokens" });
    assert_eq!(parse_reply(Openai, &cut).1.stop, Stop::MaxTokens);

    let refused = json!({ "status": "completed", "output": [{ "type": "message", "content": [
        { "type": "refusal", "refusal": "I can't help with that." }
    ]}]});
    assert_eq!(parse_reply(Openai, &refused).1.stop, Stop::Refusal);

    let garbled = json!({ "status": "completed", "output": [
        { "type": "function_call", "call_id": "c", "name": "set_tempo", "arguments": "{\"bpm\":" }
    ]});
    let (_, reply) = parse_reply(Openai, &garbled);
    assert_eq!(
        reply.calls[0].args,
        Value::Null,
        "the tool answers with an error"
    );
}

// ─── Anthropic Messages ───────────────────────────────────────────────────────

#[test]
fn anthropic_body_caches_the_stable_prefix_and_leaves_tools_unstrict() {
    let tools = tools();
    let items = [Item::User("Slower, please.".into())];
    let extra = json!({ "output_config": { "effort": "low" } });
    let body = build_body(
        Anthropic,
        "claude-haiku-5-5",
        &request(&tools, &items),
        &extra,
    );
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(body["max_tokens"], 900);
    assert_eq!(body["system"][0]["text"], "You are the Producer.");
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["output_config"]["effort"], "low");
    let tool = &body["tools"][0];
    assert_eq!(tool["name"], "set_tempo");
    assert_eq!(
        tool["input_schema"]["required"],
        json!(["bpm"]),
        "schema passed as written"
    );
    assert!(tool.get("strict").is_none() && tool.get("type").is_none());
    assert_eq!(
        body["messages"],
        json!([{ "role": "user", "content": "Slower, please." }])
    );
    assert!(body.get("temperature").is_none() && body.get("input").is_none());
}

fn anthropic_tool_reply() -> Value {
    json!({
        "stop_reason": "tool_use",
        "content": [
            { "type": "thinking", "thinking": "", "signature": "sig" },
            { "type": "text", "text": "Slowing it down." },
            { "type": "tool_use", "id": "toolu_1", "name": "set_tempo", "input": { "bpm": 96 } }
        ],
        "usage": { "input_tokens": 12, "cache_creation_input_tokens": 300,
                   "cache_read_input_tokens": 2000, "output_tokens": 41 }
    })
}

#[test]
fn anthropic_reply_counts_cached_tokens_and_keeps_thinking_for_replay() {
    let (usage, reply) = parse_reply(Anthropic, &anthropic_tool_reply());
    assert_eq!((usage.input, usage.output), (2312, 41));
    assert_eq!(reply.stop, Stop::ToolUse);
    assert_eq!(reply.text, "Slowing it down.");
    assert_eq!(
        reply.calls,
        vec![ToolCall {
            id: "toolu_1".into(),
            name: "set_tempo".into(),
            args: json!({ "bpm": 96 })
        }]
    );
    assert_eq!(reply.raw[0]["type"], "thinking");
}

#[test]
fn anthropic_next_round_is_assistant_content_then_one_user_message_of_results() {
    let tools = tools();
    let (_, reply) = parse_reply(Anthropic, &anthropic_tool_reply());
    let items = [
        Item::User("Slower, please.".into()),
        Item::Assistant(reply.raw.clone()),
        Item::Results(vec![result("toolu_1", false, "track 3 is locked")]),
    ];
    let body = build_body(Anthropic, "m", &request(&tools, &items), &Value::Null);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["content"], reply.raw);
    assert_eq!(
        messages[2],
        json!({ "role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu_1",
            "content": "track 3 is locked", "is_error": true
        }]})
    );
}

#[test]
fn anthropic_stop_reasons_map_to_stops() {
    for (reason, stop) in [
        ("end_turn", Stop::End),
        ("max_tokens", Stop::MaxTokens),
        ("refusal", Stop::Refusal),
    ] {
        let reply = json!({ "stop_reason": reason, "content": [{ "type": "text", "text": "x" }] });
        assert_eq!(parse_reply(Anthropic, &reply).1.stop, stop, "{reason}");
    }
}

// ─── both ─────────────────────────────────────────────────────────────────────

#[test]
fn an_empty_or_malformed_reply_ends_the_turn_without_a_panic() {
    for kind in [Openai, Anthropic] {
        for reply in [
            json!({}),
            json!({ "output": 7, "content": "x" }),
            json!(null),
        ] {
            let (usage, parsed) = parse_reply(kind, &reply);
            assert_eq!(usage.total(), 0);
            assert_eq!(parsed.stop, Stop::End);
            assert!(parsed.text.is_empty() && parsed.calls.is_empty());
        }
    }
}
