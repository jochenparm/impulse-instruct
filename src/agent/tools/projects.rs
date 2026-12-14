//! The Producer's project tools: listing the projects, and staging a
//! checkpoint, an open, a new project or a copy for after the turn.

use serde_json::{Map, Value, json};

use super::{Effect, Stage, World, listing, read_tool};
use crate::llm::chat::ToolDef;
use crate::projects::Named;

/// The Producer's tools for its projects, offered where there are projects.
/// A project is always saved; checkpoints, opening, starting and
/// duplicating one happen once the turn is over.
pub(super) const PROJECT_TOOLS: [&str; 6] = [
    "checkpoint_project",
    "open_project",
    "new_project",
    "duplicate_project",
    "freeze_track",
    "bounce_in_place",
];
pub(super) const LIST_PROJECTS: &str = "list_projects";

pub fn project_tools() -> [ToolDef; 7] {
    let track = json!({"track":{"type":"integer","minimum":0}});
    let name = |what: &str| json!({ "type": "string", "description": what });
    [
        read_tool(
            LIST_PROJECTS,
            "The projects on this machine by name, which one is open, and whether it keeps \
             history and its checkpoints. Every change is saved as it lands.",
            json!({}),
            &[],
        ),
        read_tool(
            "checkpoint_project",
            "Name the project as it stands once this turn is over, with this turn's changes, \
             as a checkpoint. Refused with the reason when the project keeps no history.",
            json!({ "name": name("The checkpoint's name, e.g. Verse ready.") }),
            &["name"],
        ),
        read_tool(
            "open_project",
            "Open a project once this turn is over, in place of this one, which stays saved.",
            json!({ "name": name("The project's name, from list_projects.") }),
            &["name"],
        ),
        read_tool(
            "new_project",
            "Start an empty project once this turn is over, in place of this one, which stays \
             saved.",
            json!({}),
            &[],
        ),
        read_tool(
            "duplicate_project",
            "Copy this project with its history under a new name once this turn is over, with \
             this turn's changes, and go on in the copy.",
            json!({ "name": name("A name no project has.") }),
            &["name"],
        ),
        read_tool(
            "freeze_track",
            "Render a track through its devices and stop those devices until unfreeze_track. Use in its own turn.",
            track.clone(),
            &["track"],
        ),
        read_tool(
            "bounce_in_place",
            "Replace a track's material and devices with rendered audio in one undoable edit. Use in its own turn.",
            track,
            &["track"],
        ),
    ]
}

/// The projects there are, as rows.
pub(super) fn list_projects(world: &World<'_>) -> Result<String, String> {
    let projects = world.projects.ok_or("there are no project files here")?;
    let status = projects.status();
    let history = match (status.history_enabled, &status.history_off_reason) {
        _ if status.history_pending => "history pending".into(),
        (true, _) if status.checkpoints.is_empty() => "history on, no checkpoints".into(),
        (true, _) => format!("history on, checkpoints: {}", status.checkpoints.join(", ")),
        (false, Some(why)) => format!("history off: {why}"),
        (false, None) => "history off".into(),
    };
    let rows: Vec<String> = projects
        .list()?
        .into_iter()
        .map(|listed| match listed.error {
            Some(why) => format!("{} (cannot be opened: {why})", listed.name),
            None => listed.name,
        })
        .collect();
    Ok(format!(
        "Open: \"{}\" ({history}).\n{}",
        status.name,
        listing(rows, "projects")
    ))
}

/// Stage a project tool: the work happens once the turn has landed.
pub(super) fn project(
    stage: &mut Stage,
    world: &World<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let projects = world.projects.ok_or("there are no project files here")?;
    let effect = match name {
        "freeze_track" | "bounce_in_place" => {
            if !stage.effects.is_empty() || !stage.cmds.is_empty() {
                return Err("render a track in its own turn".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Target {
                track: crate::model::TrackId,
            }
            let Target { track } =
                serde_json::from_value(args.clone().into()).map_err(|e| e.to_string())?;
            let project = &stage.session.project;
            crate::command::freeze::ready(project, &stage.session.perf, &stage.author, track)
                .map_err(|why| why.to_string())?;
            let target = project.track(track).ok_or("no such track")?.clone();
            let replace = name == "bounce_in_place";
            if target.frozen.is_some() && !replace {
                return Err("the track is already frozen".into());
            }
            Effect::RenderTrack { target, replace }
        }
        "checkpoint_project" | "duplicate_project"
            if stage
                .effects
                .iter()
                .any(|e| matches!(e, Effect::LoadSound { .. })) =>
        {
            // The sound is put in place after the turn, on its own: a
            // checkpoint or copy in the same turn could catch the patch before it.
            return Err(format!(
                "load_sound and {name} need separate turns: call {name} in the next"
            ));
        }
        "checkpoint_project" | "duplicate_project" => {
            let target = Named::parse(args)?;
            crate::projects::file::valid_name(&target)?;
            match name {
                "checkpoint_project" => Effect::CheckpointProject { name: target },
                _ => Effect::DuplicateProject { name: target },
            }
        }
        "open_project" => {
            let name = Named::parse(args)?;
            if !projects.list()?.iter().any(|listed| listed.name == name) {
                return Err(format!(
                    "there is no project named \"{name}\"; list_projects lists them"
                ));
            }
            Effect::OpenProject { name }
        }
        _ if !args.is_empty() => return Err(format!("{name} takes no arguments")),
        _ => Effect::NewProject,
    };
    stage.effects.push(effect);
    Ok(json!({ "ok": true, "done": "once this turn is over" }))
}
