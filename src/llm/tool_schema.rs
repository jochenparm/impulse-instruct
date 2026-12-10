// ─── llm/tool_schema.rs ───────────────────────────────────────────────────────
// Tool definitions for provider "strict" tool calling.
//
// Tool arguments are Rust types; `schemars` derives their JSON Schema and
// `strictify` reduces it to the subset OpenAI's strict mode documents
// (Structured Outputs guide, "Supported schemas"):
//
//   • every object has `additionalProperties: false` and lists every
//     property in `required`; an optional field is a nullable one
//   • `$defs` / `$ref` stay as they are (references and recursion are allowed)
//   • keywords outside the documented list are removed
//
// Pure; tested in `tests/tool_schema_tests.rs`.

use schemars::Schema;
use schemars::transform::{RecursiveTransform, Transform};
use serde_json::{Value, json};

/// Schema keywords the strict subset documents.  Anything else is dropped.
const KEEP: [&str; 20] = [
    "$defs",
    "$ref",
    "additionalProperties",
    "anyOf",
    "const",
    "description",
    "enum",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "format",
    "items",
    "maxItems",
    "maximum",
    "minItems",
    "minimum",
    "multipleOf",
    "pattern",
    "properties",
    "required",
    "type",
];

/// The string formats strict mode accepts; schemars also emits `uint8`,
/// `double` and the like.
const FORMATS: [&str; 9] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "ipv4",
    "ipv6",
    "uuid",
];

fn keeps(key: &str, value: &Value) -> bool {
    KEEP.contains(&key) && (key != "format" || value.as_str().is_some_and(|f| FORMATS.contains(&f)))
}

fn is_nullable(schema: &Value) -> bool {
    let ty = &schema["type"];
    ty == "null"
        || ty.as_array().is_some_and(|t| t.iter().any(|n| n == "null"))
        || schema["anyOf"]
            .as_array()
            .is_some_and(|any| any.iter().any(is_nullable))
}

/// One schema node; `RecursiveTransform` walks the subschemas.
fn strict_node(schema: &mut Schema) {
    let Some(s) = schema.as_object_mut() else {
        return;
    };
    // The subset names `anyOf` only; schemars writes `oneOf` for enums whose
    // variants carry data or doc comments.
    if let Some(one_of) = s.remove("oneOf") {
        s.insert("anyOf".into(), one_of);
    }
    // A numeric limit that has to go stays visible to the model.
    let limits: Vec<String> = s
        .iter()
        .filter(|(key, value)| !keeps(key, value) && value.is_number())
        .map(|(key, value)| format!("{key}: {value}"))
        .collect();
    s.retain(|key, value| keeps(key, value));
    if !limits.is_empty() {
        let text = s.get("description").and_then(Value::as_str);
        let text = format!("{} ({})", text.unwrap_or_default(), limits.join(", "));
        s.insert("description".into(), text.trim_start().into());
    }
    if s.contains_key("properties") || s.get("type").is_some_and(|t| t == "object") {
        let required = s.remove("required").unwrap_or_default();
        let mut names = Vec::new();
        let properties = s.get_mut("properties").and_then(Value::as_object_mut);
        for (name, property) in properties.into_iter().flatten() {
            let listed = required
                .as_array()
                .is_some_and(|r| r.iter().any(|n| n == name));
            if !listed && !is_nullable(property) {
                *property = json!({ "anyOf": [property.take(), { "type": "null" }] });
            }
            names.push(Value::from(name.as_str()));
        }
        s.insert("required".into(), names.into());
        s.insert("additionalProperties".into(), false.into());
    }
}

/// Reduce a schemars-derived schema to the strict-mode subset.
///
/// A property that was not `required` becomes nullable, so the model may send
/// `null` for it: declare such a field as `Option<T>`, not `#[serde(default)]`.
pub fn strictify(mut schema: Value) -> Value {
    if let Ok(root) = <&mut Schema>::try_from(&mut schema) {
        RecursiveTransform(strict_node).transform(root);
    }
    schema
}

/// A strict function tool for the OpenAI Responses API (`tools[]`).
pub fn tool_def(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "name": name,
        "description": description,
        "parameters": strictify(parameters),
        "strict": true,
    })
}
