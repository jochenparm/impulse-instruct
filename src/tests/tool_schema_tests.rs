// ─── tests/tool_schema_tests.rs ───────────────────────────────────────────────
// Strict tool schemas (src/llm/tool_schema.rs) on two sample argument types.
// No network, except the one ignored live round trip at the end.

use crate::llm::tool_schema::{strictify, tool_def};
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct ClipWrite {
    track: u32,
    scene: u32,
    #[schemars(range(min = 1, max = 64))]
    bars: u8,
    notes: Vec<Note>,
    mode: Mode,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Note {
    beat: f64,
    len: f64,
    pitch: u8,
    vel: u8,
    prob: Option<u8>,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
enum Mode {
    Replace,
    Merge,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct ParamSet {
    track: u32,
    param: String,
    value: f64,
}

fn strict<T: JsonSchema>() -> Value {
    strictify(schema_for!(T).to_value())
}

/// Every object schema in `schema`, nested ones and `$defs` included.
fn objects(schema: &Value) -> Vec<&Value> {
    let mut found = Vec::new();
    let mut todo = vec![schema];
    while let Some(value) = todo.pop() {
        match value {
            Value::Object(map) => {
                if map.get("type").is_some_and(|t| t == "object") {
                    found.push(value);
                }
                todo.extend(map.values());
            }
            Value::Array(items) => todo.extend(items),
            _ => {}
        }
    }
    found
}

#[test]
fn every_object_is_closed_and_requires_every_property() {
    let (clip, param) = (strict::<ClipWrite>(), strict::<ParamSet>());
    assert_eq!(objects(&clip).len(), 2, "ClipWrite and Note");
    assert_eq!(objects(&param).len(), 1);
    for object in objects(&clip).into_iter().chain(objects(&param)) {
        assert_eq!(object["additionalProperties"], false, "{object}");
        let names: Vec<&String> = object["properties"].as_object().unwrap().keys().collect();
        assert_eq!(object["required"], json!(names), "{object}");
    }
}

#[test]
fn optional_field_is_required_and_nullable() {
    let note = &strict::<ClipWrite>()["$defs"]["Note"];
    assert!(
        note["required"]
            .as_array()
            .unwrap()
            .contains(&json!("prob"))
    );
    assert_eq!(
        note["properties"]["prob"],
        json!({ "type": ["integer", "null"], "minimum": 0, "maximum": 255 })
    );
}

#[test]
fn undocumented_keywords_go_and_documented_ranges_stay() {
    let schema = strict::<ClipWrite>();
    let text = schema.to_string();
    for gone in ["\"format\"", "\"$schema\"", "\"title\""] {
        assert!(!text.contains(gone), "{gone} left in {text}");
    }
    let properties = &schema["properties"];
    assert_eq!(
        properties["bars"],
        json!({ "type": "integer", "minimum": 1, "maximum": 64 })
    );
    assert_eq!(
        properties["track"],
        json!({ "type": "integer", "minimum": 0 })
    );
    // References stay references.
    assert_eq!(properties["mode"], json!({ "$ref": "#/$defs/Mode" }));
    assert_eq!(
        properties["notes"]["items"],
        json!({ "$ref": "#/$defs/Note" })
    );
    assert_eq!(
        schema["$defs"]["Mode"],
        json!({ "type": "string", "enum": ["Replace", "Merge"] })
    );
    assert_eq!(
        strict::<ParamSet>()["properties"],
        json!({
            "track": { "type": "integer", "minimum": 0 },
            "param": { "type": "string" },
            "value": { "type": "number" },
        })
    );
}

#[test]
fn hand_written_schema_gets_the_same_treatment() {
    let out = strictify(json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Clip name", "minLength": 1, "maxLength": 8 },
            // A property may be named like a keyword.
            "format": { "type": "string", "default": "midi" },
            "kind": { "oneOf": [{ "const": "a" }, { "const": "b" }] },
        },
        "required": ["name", "kind"],
    }));
    // A removed numeric limit moves into the description.
    let name = &out["properties"]["name"];
    let description = name["description"].as_str().unwrap();
    assert!(description.starts_with("Clip name ("), "{description}");
    assert!(description.contains("minLength: 1") && description.contains("maxLength: 8"));
    assert!(name.get("minLength").is_none() && name.get("maxLength").is_none());
    // An optional field that was not nullable becomes nullable.
    assert_eq!(
        out["properties"]["format"],
        json!({ "anyOf": [{ "type": "string" }, { "type": "null" }] })
    );
    assert!(
        out["required"]
            .as_array()
            .unwrap()
            .contains(&json!("format"))
    );
    assert_eq!(
        out["properties"]["kind"],
        json!({ "anyOf": [{ "const": "a" }, { "const": "b" }] })
    );
}

#[test]
fn tool_def_is_a_strict_function_tool() {
    let tool = tool_def(
        "param_set",
        "Set a parameter.",
        schema_for!(ParamSet).to_value(),
    );
    assert_eq!(tool["type"], "function");
    assert_eq!(tool["name"], "param_set");
    assert_eq!(tool["description"], "Set a parameter.");
    assert_eq!(tool["strict"], true);
    assert_eq!(tool["parameters"], strict::<ParamSet>());
    assert_eq!(strictify(strict::<ClipWrite>()), strict::<ClipWrite>());
}

#[test]
fn strict_arguments_deserialize_into_the_types() {
    let clip: ClipWrite = serde_json::from_value(json!({
        "track": 1, "scene": 2, "bars": 1, "mode": "Merge",
        "notes": [{ "beat": 0.0, "len": 0.25, "pitch": 36, "vel": 100, "prob": null }],
    }))
    .unwrap();
    let note = Note {
        beat: 0.0,
        len: 0.25,
        pitch: 36,
        vel: 100,
        prob: None,
    };
    let expected = ClipWrite {
        track: 1,
        scene: 2,
        bars: 1,
        notes: vec![note],
        mode: Mode::Merge,
    };
    assert_eq!(clip, expected);
    let param: ParamSet =
        serde_json::from_value(json!({ "track": 1, "param": "cutoff", "value": 0.4 })).unwrap();
    let expected = ParamSet {
        track: 1,
        param: "cutoff".into(),
        value: 0.4,
    };
    assert_eq!(param, expected);
}

// ─── live check (billed) ──────────────────────────────────────────────────────

/// Print what the round trip is about: status, output items, usage.
fn report(turn: &str, reply: &Value) {
    let mut output = reply["output"].clone();
    for item in output.as_array_mut().into_iter().flatten() {
        if let Some(blob) = item.get_mut("encrypted_content") {
            *blob = format!("<{} chars>", blob.as_str().map_or(0, str::len)).into();
        }
    }
    let usage = &reply["usage"];
    println!(
        "── {turn}: status {} incomplete_details {}\noutput {output:#}\nusage {usage}\n\
         cached tokens reported: {}",
        reply["status"],
        reply["incomplete_details"],
        usage["input_tokens_details"]["cached_tokens"].is_u64()
    );
}

#[test]
#[ignore = "bills two real gpt-6-luna calls (OPENAI_API_KEY from env or .env)"]
fn live_strict_tool_call_round_trip() {
    let key = crate::secrets::get("OPENAI_API_KEY").expect("OPENAI_API_KEY (environment or .env)");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .http_status_as_error(false)
        .build()
        .into();
    // One request, no retry.
    let post = |body: &Value| -> Value {
        let response = agent
            .post("https://api.openai.com/v1/responses")
            .header("authorization", format!("Bearer {key}"))
            .send_json(body)
            .expect("the request reaches the provider");
        let code = response.status().as_u16();
        let text = response.into_body().read_to_string().expect("a body");
        // A 401 body quotes part of the key: do not print it.
        assert_ne!(code, 401, "the provider rejected the key");
        let head: String = text.chars().take(800).collect();
        assert!((200..300).contains(&code), "HTTP {code}: {head}");
        serde_json::from_str(&text).expect("a JSON body")
    };
    let tools = json!([
        tool_def(
            "clip_write",
            "Write notes into a clip. beat and len are in quarter notes from the clip start, \
             pitch is a MIDI note number (kick drum = 36), vel is 1-127, prob is a percent \
             chance or null for always.",
            schema_for!(ClipWrite).to_value(),
        ),
        tool_def(
            "param_set",
            "Set one device parameter on a track to a value from 0 to 1.",
            schema_for!(ParamSet).to_value(),
        ),
    ]);
    let request = |input: &[Value]| {
        json!({
            "model": "gpt-6-luna",
            "input": input,
            "tools": tools,
            "reasoning": { "effort": "low" },
            "max_output_tokens": 300,
            // Stateless: the reasoning items come back encrypted and are replayed below.
            "store": false,
            "include": ["reasoning.encrypted_content"],
        })
    };
    let mut input = vec![json!({
        "role": "user",
        "content": "Write a one-bar four-on-the-floor kick pattern on track 1, scene 1, \
                    using clip_write.",
    })];

    let first = post(&request(&input));
    report("first", &first);
    let output = first["output"].as_array().expect("output items");
    let calls: Vec<&Value> = output
        .iter()
        .filter(|item| item["type"] == "function_call")
        .collect();
    let call = calls
        .iter()
        .find(|call| call["name"] == "clip_write")
        .expect("a clip_write function call");
    let arguments = call["arguments"].as_str().expect("arguments as a string");
    let clip: ClipWrite = serde_json::from_str(arguments).expect("arguments match ClipWrite");
    assert!(clip.notes.len() >= 4, "{clip:?}");

    // Second turn: the first turn's output items in order, then one result per call.
    input.extend(output.iter().cloned());
    input.extend(calls.iter().map(|call| {
        json!({
            "type": "function_call_output",
            "call_id": call["call_id"],
            "output": "{\"ok\":true}",
        })
    }));
    let second = post(&request(&input));
    report("second", &second);
    let finished = second["output"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["type"] == "message" || item["type"] == "function_call")
    });
    assert!(finished, "neither text nor a further call");
}
