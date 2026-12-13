//! Named command arguments shared by model tools, HTTP, MCP and OSC.
use std::collections::BTreeMap;
use std::sync::LazyLock;

use schemars::generate::SchemaSettings;
use serde_json::{Map, Value};

use super::Command;

pub(crate) const RECORDING_CONTROLS: &[&str] = &[
    "record",
    "arm_track",
    "set_record_input",
    "set_audio_input",
    "record_takes",
    "audition_take",
    "record_scene",
    "record_timeline",
    "arm_automation",
    "touch_automation",
    "set_record_settings",
];

pub struct CommandTool {
    pub description: String,
    pub parameters: Map<String, Value>,
}

pub static COMMAND_TOOLS: LazyLock<BTreeMap<String, CommandTool>> = LazyLock::new(|| {
    let settings = SchemaSettings::draft2020_12().with(|s| s.inline_subschemas = true);
    let root = settings
        .into_generator()
        .into_root_schema_for::<Command>()
        .to_value();
    let mut tools = BTreeMap::new();
    for variant in root["oneOf"]
        .as_array()
        .expect("internally tagged Command schema")
    {
        let mut parameters = variant.as_object().unwrap().clone();
        let props = parameters
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .unwrap();
        let tag = props
            .remove("cmd")
            .expect("every command has its serde tag");
        let name = tag["const"].as_str().expect("a command name is a string");
        if let Some(fields) = parameters.get_mut("required").and_then(Value::as_array_mut) {
            fields.retain(|field| field != "cmd");
        }
        let description = parameters
            .remove("description")
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| name.replace('_', " "));
        parameters.insert("additionalProperties".into(), Value::Bool(false));
        tools.insert(
            name.to_owned(),
            CommandTool {
                description,
                parameters,
            },
        );
    }
    tools
});

pub fn from_named(name: &str, mut args: Map<String, Value>) -> Result<Command, String> {
    let tool = COMMAND_TOOLS
        .get(name)
        .ok_or_else(|| format!("unknown command {name}"))?;
    let fields = tool.parameters["properties"].as_object().unwrap();
    if let Some(key) = args.keys().find(|k| !fields.contains_key(*k)) {
        return Err(format!("{name} has no argument {key}"));
    }
    args.insert("cmd".into(), Value::String(name.into()));
    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn set_track_color_exposes_the_palette_bounds_to_named_clients() {
        let color = crate::model::TRACK_COLORS - 1;
        let args = json!({ "track": 0, "color": color })
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            from_named("set_track_color", args).unwrap(),
            Command::SetTrackColor {
                track: crate::model::TrackId(0),
                color
            }
        );
        let schema = &COMMAND_TOOLS["set_track_color"].parameters["properties"]["color"];
        assert_eq!(schema["maximum"].as_f64(), Some(f64::from(color)));
    }

    #[test]
    fn named_tools_follow_the_enum_and_keep_their_nested_arguments_self_contained() {
        let r = schemars::schema_for!(Command).to_value();
        assert_eq!(COMMAND_TOOLS.len(), r["oneOf"].as_array().unwrap().len());
        assert_eq!(from_named("play", Map::new()), Ok(Command::Play));
        let note_tool = &COMMAND_TOOLS["add_notes"].parameters;
        assert!(note_tool["properties"]["notes"]["items"]["properties"]["pitch"].is_object());
        assert!(
            from_named(
                "set_tempo",
                json!({"cmd":"stop","bpm":100}).as_object().unwrap().clone()
            )
            .is_err()
        );
        assert!(from_named("set_tempo", Map::new()).is_err());
        assert!(
            !serde_json::to_string(&note_tool)
                .unwrap()
                .contains("\"$ref\"")
        );
    }
}
