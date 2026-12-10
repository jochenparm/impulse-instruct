//! What an agent can do.
//!
//! Its write tools are the command catalog itself, so an agent can change
//! exactly what the UI, the API and MCP can.  A few read tools let it look
//! before it acts.  During a turn every write goes to a private copy of the
//! session (the [`Stage`]); a command the copy refuses comes back to the
//! model as a readable reason and stages nothing.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::command::digest::summarize;
use crate::command::{Author, Command, Created, Session, apply};
use crate::engine::params::Parameters;
use crate::llm::chat::{ToolCall, ToolDef, ToolResult};
use crate::model::TrackId;

/// Commands an agent is never offered: only the user may lock and unlock.
const USER_ONLY: [&str; 2] = ["lock", "unlock"];
/// Most rows a list tool returns; the model narrows its query instead.
const LIST_ROWS: usize = 40;

/// A plugin the registry knows, as an agent sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginInfo {
    pub key: String,
    pub name: String,
    pub vendor: String,
    pub instrument: bool,
}

/// What a tool can see besides the staged project.
pub struct World<'a> {
    pub plugins: &'a [PluginInfo],
    /// The parameters of `plugin` running on a track, if it runs there.
    pub params: &'a dyn Fn(TrackId, &str) -> Option<Arc<Parameters>>,
}

/// A turn's private copy of the session and what the turn did to it.
pub struct Stage {
    pub session: Session,
    pub author: Author,
    /// Every command the copy accepted, in order: the turn's transaction.
    pub cmds: Vec<Command>,
    /// What those commands created on the copy.
    pub created: Vec<Created>,
    /// Calls that were refused or malformed.
    pub refused: usize,
}

impl Stage {
    pub fn new(session: Session, author: Author) -> Stage {
        Stage {
            session,
            author,
            cmds: Vec::new(),
            created: Vec::new(),
            refused: 0,
        }
    }
}

fn read_tool(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

/// The Producer's tools: the read tools, then every command but the
/// user-only ones, in the catalog's (alphabetical) order so the list is the
/// same bytes on every call and the provider can cache it.
pub fn producer_tools() -> Vec<ToolDef> {
    let track = json!({ "type": "integer", "minimum": 0, "description": "Track id." });
    let query = json!({
        "type": ["string", "null"],
        "description": "Words that must all occur in a row, or null for everything."
    });
    let mut tools = vec![
        read_tool(
            "get_project",
            "The project as it stands in this turn, your own changes included: tempo, tracks, \
             clips, what plays, locks.",
            json!({}),
            &[],
        ),
        read_tool(
            "get_track",
            "One track with every note of its clips.",
            json!({ "track": track }),
            &["track"],
        ),
        read_tool(
            "list_plugins",
            "Plugins installed on this machine. A row's key is what set_instrument takes.",
            json!({ "query": query }),
            &["query"],
        ),
        read_tool(
            "list_params",
            "Parameters of the instrument running on a track: id, name, range, steps and \
             current value, in the plugin's own units. set_param takes the id.",
            json!({ "track": track, "query": query }),
            &["track", "query"],
        ),
    ];
    tools.extend(
        COMMAND_TOOLS
            .iter()
            .filter(|(name, _)| !USER_ONLY.contains(&name.as_str()))
            .map(|(name, tool)| ToolDef {
                name: name.clone(),
                description: tool.description.clone(),
                parameters: Value::Object(tool.parameters.clone()),
            }),
    );
    tools
}

fn matches(row: &str, query: Option<&str>) -> bool {
    let row = row.to_lowercase();
    query
        .unwrap_or("")
        .split_whitespace()
        .all(|word| row.contains(&word.to_lowercase()))
}

/// At most [`LIST_ROWS`] rows, and a note when more matched.
fn listing(rows: Vec<String>, what: &str) -> String {
    if rows.is_empty() {
        return format!("No {what} match.");
    }
    let more = rows.len().saturating_sub(LIST_ROWS);
    let mut out = rows[..rows.len() - more].join("\n");
    if more > 0 {
        out += &format!("\n({more} more: narrow the query)");
    }
    out
}

fn track_arg(args: &Map<String, Value>) -> Result<TrackId, String> {
    args.get("track")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
        .map(TrackId)
        .ok_or_else(|| "track must be a track id".to_string())
}

fn read(
    stage: &Stage,
    world: &World<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Option<Result<String, String>> {
    let Session { project, perf } = &stage.session;
    let query = args.get("query").and_then(Value::as_str);
    Some(match name {
        "get_project" => Ok(summarize(project, perf, None)),
        "get_track" => track_arg(args).and_then(|id| match project.track(id) {
            Some(_) => Ok(summarize(project, perf, Some(id))),
            None => Err(format!("there is no {id}")),
        }),
        "list_plugins" => Ok(listing(
            world
                .plugins
                .iter()
                .map(|p| {
                    let kind = if p.instrument { "instrument" } else { "effect" };
                    format!("{}  {} ({}, {kind})", p.key, p.name, p.vendor)
                })
                .filter(|row| matches(row, query))
                .collect(),
            "plugins",
        )),
        "list_params" => track_arg(args).and_then(|id| {
            let track = project.track(id).ok_or_else(|| format!("there is no {id}"))?;
            let plugin = track
                .instrument
                .as_ref()
                .ok_or_else(|| format!("{id} has no instrument"))?;
            let bank = (world.params)(id, &plugin.plugin).ok_or_else(|| {
                format!("{} is not running on {id} yet: its parameters are known once this turn has been applied", plugin.plugin)
            })?;
            let rows = bank
                .info
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let steps = if p.steps > 0 { format!(", {} steps", p.steps) } else { String::new() };
                    let group = if p.group.is_empty() { String::new() } else { format!(" [{}]", p.group) };
                    format!(
                        "{}  {}{group}: {}..{}{steps}, now {} {}",
                        p.id, p.name, p.min, p.max, bank.value(i), p.unit
                    )
                })
                .filter(|row| matches(row, query))
                .collect();
            Ok(listing(rows, "parameters"))
        }),
        _ => return None,
    })
}

/// What the live conductor would refuse for reasons the pure `apply` cannot
/// see: a plugin nobody installed, a parameter the instrument does not have.
/// Checked here too, so the model hears it now and not after the turn.
fn check_world(stage: &Stage, world: &World<'_>, cmd: &Command) -> Result<(), String> {
    match cmd {
        Command::SetInstrument {
            plugin: Some(key), ..
        } => {
            if !world.plugins.iter().any(|p| &p.key == key) {
                return Err(format!("no plugin {key}; list_plugins shows the keys"));
            }
        }
        Command::SetParam {
            track,
            plugin,
            id,
            value,
        } => {
            let running = stage
                .session
                .project
                .track(*track)
                .and_then(|t| t.instrument.as_ref())
                .is_some_and(|i| &i.plugin == plugin);
            let bank = (world.params)(*track, plugin).filter(|_| running).ok_or_else(|| {
                format!("{plugin} is not running on {track}; a newly set instrument's parameters can be set in the next turn")
            })?;
            let p = bank
                .get(*id)
                .ok_or_else(|| format!("{plugin} has no parameter {id}; list_params shows them"))?;
            if !(p.min..=p.max).contains(value) {
                return Err(format!("{} must be in {}..={}", p.name, p.min, p.max));
            }
        }
        _ => {}
    }
    Ok(())
}

fn write(
    stage: &mut Stage,
    world: &World<'_>,
    name: &str,
    args: Map<String, Value>,
) -> Result<Value, String> {
    if USER_ONLY.contains(&name) {
        return Err("only the user may lock and unlock".into());
    }
    let cmd = from_named(name, args)?;
    check_world(stage, world, &cmd)?;
    // `apply` consumes the session; the clone shares the project's data.
    let (session, created) = apply(stage.session.clone(), &cmd, &stage.author, 0)
        .map_err(|refusal| refusal.to_string())?;
    stage.session = session;
    stage.cmds.push(cmd);
    stage.created.extend(created);
    Ok(match created {
        Some(created) => json!({ "ok": true, "created": created }),
        None => json!({ "ok": true }),
    })
}

/// Run one call against the stage.  Never panics on what a model sends.
pub fn run_tool(stage: &mut Stage, world: &World<'_>, call: &ToolCall) -> ToolResult {
    let outcome = match call.args.as_object() {
        None => Err("the arguments were not a JSON object".to_string()),
        Some(args) => match read(stage, world, &call.name, args) {
            Some(text) => text.map(Value::String),
            None => write(stage, world, &call.name, args.clone()),
        },
    };
    let (ok, content) = match outcome {
        Ok(Value::String(text)) => (true, text),
        Ok(value) => (true, value.to_string()),
        Err(reason) => {
            stage.refused += 1;
            (false, json!({ "ok": false, "reason": reason }).to_string())
        }
    };
    ToolResult {
        call_id: call.id.clone(),
        ok,
        content,
    }
}
