//! Streamable HTTP MCP. Each mutation enters the same conductor as the UI.
use std::sync::LazyLock;

use axum::Router;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use rmcp::{ErrorData, RoleServer, ServerHandler, service::RequestContext};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::command::{
    At, Author, Command,
    catalog::{COMMAND_TOOLS, RECORDING_CONTROLS, from_named},
};
use crate::conductor::Handle;
use crate::projects::{Handle as Projects, Named};

use super::history::Direction;
use super::projects::{blocking, listing, scoped};

struct Server(Handle, Option<Projects>, super::history::Moves);

/// A tool's schema that takes one name.
fn named(what: &str) -> Value {
    json!({"type":"object","properties":{"name":{"type":"string","description":what}},"required":["name"],"additionalProperties":false})
}

static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let commands = COMMAND_TOOLS
        .iter()
        .filter(|(name, _)| !RECORDING_CONTROLS.contains(&name.as_str()));
    let mut tools: Vec<_> = commands
        .clone()
        .map(|(name, cmd)| {
            Tool::new(
                name.clone(),
                cmd.description.clone(),
                cmd.parameters.clone(),
            )
        })
        .collect();
    let relative = json!({"type":"object","properties":{"epoch":{"type":"integer","minimum":0},"move_id":{"type":"integer","minimum":1}},"additionalProperties":false});
    let render = json!({"type":"object","properties":{"track":{"type":"integer","minimum":0},"epoch":{"type":"integer","minimum":0}},"required":["track"],"additionalProperties":false});
    let extra = [
        (
            "freeze_track",
            "Render a track through its devices and stop those devices until unfreeze_track. Pass the project epoch to guard against a project change.",
            render.clone(),
        ),
        (
            "bounce_in_place",
            "Replace a track's material and devices with rendered audio in one undoable edit. Pass the project epoch to guard against a project change.",
            render,
        ),
        (
            "get_project",
            "Read the project, performance, and available undo and redo.",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        ),
        (
            "list_projects",
            "List the projects by name and which one is open, with whether it keeps history and its checkpoints. Every project is always saved.",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        ),
        (
            "open_project",
            "Open a project by name in place of the open one, which stays saved.",
            named("The project's name, from list_projects."),
        ),
        (
            "new_project",
            "Start an empty project under a new name in place of the open one, which stays saved.",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        ),
        (
            "checkpoint_project",
            "Name the open project's current state as a checkpoint. Refused with the reason when the project keeps no history.",
            named("The checkpoint's name."),
        ),
        (
            "duplicate_project",
            "Copy the open project, with its history, under a new name and open the copy.",
            named("A name no project has."),
        ),
        (
            "rename_project",
            "Give the open project a new name.",
            named("A name no project has."),
        ),
        (
            "get_history",
            "Read the history as a tree: every retained step (id, parent, author, label, whether it is on the current line, its other branches, whether its state is kept), the current step, the checkpoints and the epoch. Pass move_id to read the outcome of a pending undo, redo or goto_step.",
            json!({"type":"object","properties":{"move_id":{"type":"integer","minimum":1}},"additionalProperties":false}),
        ),
        (
            "undo",
            "Undo one edit in the current project. Supply its epoch to guard against a project change. If pending, pass the returned move_id to retry the same move. A warning means the move already applied.",
            relative.clone(),
        ),
        (
            "redo",
            "Redo one edit in the current project. Supply its epoch to guard against a project change. If pending, pass the returned move_id to retry the same move. A warning means the move already applied.",
            relative,
        ),
        (
            "goto_step",
            "Make a step current by its id from get_history or by a checkpoint's name. Give the epoch get_history returned to guard against a project change. A warning means the move already applied.",
            json!({"type":"object","properties":{"step":{"type":"integer","minimum":0},"checkpoint":{"type":"string"},"epoch":{"type":"integer","minimum":0}},"additionalProperties":false}),
        ),
        (
            "get_log",
            "Read edits after a revision.",
            json!({"type":"object","properties":{"since":{"type":"integer","minimum":0}},"additionalProperties":false}),
        ),
        (
            "apply_transaction",
            "Apply several named commands as one undo step. Each item takes its named tool's arguments and a cmd field. While playing the default is the next bar. Give the epoch get_project returned to have it refused once another project is open.",
            json!({"type":"object","properties":{"label":{"type":"string"},"at":{"enum":["now","next_bar"]},"epoch":{"type":"integer","minimum":0},"cmds":{"type":"array","minItems":1,
                "items":{"type":"object","properties":{"cmd":{"enum":commands.map(|(name, _)| name).collect::<Vec<_>>()}},"required":["cmd"]}}},
                "required":["label","cmds"],"additionalProperties":false}),
        ),
    ];
    for (name, description, schema) in extra {
        tools.push(Tool::new(
            name,
            description,
            schema.as_object().unwrap().clone(),
        ));
    }
    tools
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    label: String,
    at: Option<At>,
    epoch: Option<u64>,
    cmds: Vec<Map<String, Value>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Since {
    #[serde(default)]
    since: u64,
}

impl Server {
    async fn execute(&self, name: &str, args: Map<String, Value>) -> Result<Value, String> {
        let (cmds, label, at, epoch) = match name {
            "get_project" => {
                if !args.is_empty() {
                    return Err("get_project takes no arguments".into());
                }
                let view = self.0.view();
                let mut p = view.session.project.clone();
                p.midi_files.clear();
                return Ok(
                    json!({"project":p,"performance":view.session.perf,"undo":view.undo,"redo":view.redo,"epoch":view.epoch()}),
                );
            }
            "list_projects" => {
                if !args.is_empty() {
                    return Err("list_projects takes no arguments".into());
                }
                return blocking(self.1.clone(), |p| listing(&p)).await;
            }
            "freeze_track" | "bounce_in_place" => {
                let request: super::projects::Render =
                    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
                return request
                    .run(&self.0, &self.1, Author::Mcp, name == "bounce_in_place")
                    .await;
            }
            "new_project" => {
                if !args.is_empty() {
                    return Err("new_project takes no arguments".into());
                }
                return blocking(scoped(&self.1, &self.0), |p| {
                    let rev = p.new_project(Author::Mcp)?;
                    Ok(json!({ "name": p.status().name, "rev": rev }))
                })
                .await;
            }
            "open_project" | "checkpoint_project" | "duplicate_project" | "rename_project" => {
                let target = Named::parse(&args)?;
                let tool = name.to_owned();
                return blocking(scoped(&self.1, &self.0), move |p| {
                    let rev = match tool.as_str() {
                        "open_project" => p.open(&target, Author::Mcp)?,
                        "checkpoint_project" => p.checkpoint(&target, Author::Mcp)?,
                        "duplicate_project" => p.duplicate(&target, Author::Mcp)?,
                        _ => return Ok(json!({ "name": p.rename(&target)? })),
                    };
                    Ok(json!({ "name": target, "rev": rev }))
                })
                .await;
            }
            "get_history" => {
                let query =
                    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
                return self.2.read(&self.0, query).map_err(|(_, why)| why);
            }
            "undo" | "redo" => {
                let body =
                    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
                let direction = if name == "undo" {
                    Direction::Undo
                } else {
                    Direction::Redo
                };
                return self
                    .2
                    .undo_redo(&self.0, Author::Mcp, direction, body, super::history::WAIT)
                    .await
                    .map_err(|(_, why)| why);
            }
            "goto_step" => {
                let body =
                    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
                return super::history::go_to(
                    &self.0,
                    &self.2,
                    Author::Mcp,
                    body,
                    super::history::WAIT,
                )
                .await
                .map_err(|(_, why)| why);
            }
            "get_log" => {
                let since: Since =
                    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
                let view = self.0.view();
                return Ok(
                    json!({"entries":view.log.iter().filter(|e|e.rev>since.since).collect::<Vec<_>>()}),
                );
            }
            "apply_transaction" => {
                let batch: Batch =
                    serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
                let commands: Result<Vec<Command>, String> = batch
                    .cmds
                    .into_iter()
                    .map(|mut fields| {
                        let name = fields
                            .remove("cmd")
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .ok_or("command name missing")?;
                        from_named(&name, fields)
                    })
                    .collect();
                (
                    commands?,
                    Some(batch.label),
                    batch.at.unwrap_or(At::NextBar),
                    batch.epoch,
                )
            }
            _ => (vec![from_named(name, args)?], None, At::Now, None),
        };
        match super::cmd::dispatch(&self.0, Author::Mcp, cmds, label, at, epoch).await {
            Ok(done) => Ok(done),
            Err((axum::http::StatusCode::ACCEPTED, status)) => {
                Ok(json!({"status":"pending","message":status}))
            }
            Err((_, message)) => Err(message),
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("Kapellmeister", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if request.is_some_and(|p| p.cursor.is_some()) {
            return Err(ErrorData::invalid_params("unknown cursor", None));
        }
        Ok(ListToolsResult::with_all_items(TOOLS.clone()))
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !TOOLS.iter().any(|t| t.name == req.name) {
            return Err(ErrorData::invalid_params(
                format!("unknown tool {}", req.name),
                None,
            ));
        }
        let result = match self
            .execute(&req.name, req.arguments.unwrap_or_default())
            .await
        {
            Ok(v) => CallToolResult::structured(v),
            Err(reason) => CallToolResult::structured_error(json!({"error":reason})),
        };
        Ok(result.into())
    }
}

pub(super) fn routes(
    handle: Handle,
    projects: Option<Projects>,
    moves: super::history::Moves,
) -> Router<Handle> {
    // The outer HTTP guard checks the actual bind address, Host, Origin and token for every method.
    let config = StreamableHttpServerConfig::default()
        .disable_allowed_hosts()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let svc = StreamableHttpService::new(
        move || Ok(Server(handle.clone(), projects.clone(), moves.clone())),
        LocalSessionManager::default().into(),
        config,
    );
    Router::new().route_service("/mcp", svc)
}
