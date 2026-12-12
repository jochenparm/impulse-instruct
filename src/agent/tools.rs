//! What an agent can do.
//!
//! Its write tools are the command catalog itself, so an agent can change
//! exactly what the UI, the API and MCP can.  A few read tools let it look
//! before it acts.  During a turn every write goes to a private copy of the
//! session (the [`Stage`]); a command the copy refuses comes back to the
//! model as a readable reason and stages nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::device_control::{self, DeviceQuery, NamedDeviceChange, StagedDeviceChange};
use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::command::digest::summarize;
use crate::command::{Author, Command, Created, Refusal, Session, apply};
use crate::engine::params::Parameters;
use crate::engine::supervisor::{ListenPoint, Listened};
use crate::llm::chat::{ToolCall, ToolDef, ToolResult};
use crate::model::{BusId, InsertId, SceneId, Track, TrackId};
use crate::projects::Named;

use super::sounds::{self, Sound};
use super::voice;

/// Commands an agent is never offered: only the user may lock and unlock,
/// route MIDI and bind controllers.
const USER_ONLY: [&str; 7] = [
    "lock",
    "unlock",
    "add_route",
    "set_route",
    "remove_route",
    "bind",
    "unbind",
];
/// The commands a player is offered: its own clips and notes, its cell in a
/// scene, and its own sound.  Everything else is the Producer's or the user's.
const PLAYER_COMMANDS: [&str; 21] = [
    "add_clip",
    "add_notes",
    "duplicate_clip",
    "edit_notes",
    "fold_to_scale",
    "humanize",
    "move_notes",
    "quantize",
    "remove_clip",
    "remove_notes",
    "rename_clip",
    "set_automation",
    "set_clip_length",
    "set_drum_map",
    "set_mix",
    "set_param",
    "set_scene_clip",
    "split_clip",
    "stamp_chord",
    "transpose",
    "write_notes",
];
/// The tools only the Producer has, which change who plays rather than the
/// project.
const BAND_TOOLS: [&str; 3] = ["hire_player", "dismiss_player", "plan_section"];
/// The parameters `list_params` is asked for: an insert's, or those of a
/// track's instrument.
fn bank_of(
    project: &crate::model::Project,
    world: &World<'_>,
    args: &Map<String, Value>,
) -> Result<Arc<Parameters>, String> {
    const LATER: &str =
        "is not running yet: its parameters are known once this turn has been applied";
    if let Some(id) = args.get("insert").and_then(Value::as_u64) {
        let id = InsertId(id as u32);
        let (_, _, insert) = project
            .insert(id)
            .ok_or_else(|| format!("there is no {id}"))?;
        return (world.insert_params)(id).ok_or_else(|| format!("{} {LATER}", insert.plugin));
    }
    let id = track_arg(args)?;
    let track = project
        .track(id)
        .ok_or_else(|| format!("there is no {id}"))?;
    let plugin = track
        .instrument
        .as_ref()
        .ok_or_else(|| format!("{id} has no instrument"))?;
    (world.params)(id, &plugin.plugin).ok_or_else(|| format!("{} on {id} {LATER}", plugin.plugin))
}

/// The listen tool: which point is meant, then what was heard there.
fn listen(stage: &Stage, world: &World<'_>, args: &Map<String, Value>) -> Result<String, String> {
    let project = &stage.session.project;
    let id = |key: &str| args.get(key).and_then(Value::as_u64).map(|n| n as u32);
    let (at, name) = match (id("track").map(TrackId), id("bus").map(BusId)) {
        (Some(_), Some(_)) => return Err("give a track or a bus, not both".into()),
        (Some(id), None) => {
            let track = project
                .track(id)
                .ok_or_else(|| format!("there is no {id}"))?;
            (ListenPoint::Track(id), format!("{id} \"{}\"", track.name))
        }
        (None, Some(id)) => {
            let bus = project.bus(id).ok_or_else(|| format!("there is no {id}"))?;
            (ListenPoint::Bus(id), format!("{id} \"{}\"", bus.name))
        }
        (None, None) => (ListenPoint::Master, "The master".to_string()),
    };
    let seconds = args.get("seconds").and_then(Value::as_f64).unwrap_or(4.0);
    let (heard, bar_seconds) = (world.listen)(at, seconds.clamp(1.0, 8.0) as f32)?;
    Ok(super::listen::report(&name, &heard, bar_seconds))
}

/// A player's one-call tool for its part of the next section.
const WRITE_PART: &str = "write_part";
/// The Producer's tool for speaking; offered only while a voice is chosen.
const SAY: &str = "say";
/// Lines the Producer may speak in one turn.
const SAY_MOST: usize = 2;

/// The tool a Producer has while the user has chosen a voice.
pub fn say_tool() -> ToolDef {
    read_tool(
        SAY,
        "Say one short line aloud to the user. It is spoken once this turn is over, on the \
         project's Voice track (made if there is none), through that track's effects. Speak \
         when the user spoke to you or when a word is worth more than a change; keep it to a \
         sentence.",
        json!({ "text": { "type": "string", "description": "What to say, in plain words." } }),
        &["text"],
    )
}

/// Stage a spoken line: the voice track, made if there is none, and the
/// line for after the turn.
fn say(stage: &mut Stage, world: &World<'_>, args: &Map<String, Value>) -> Result<Value, String> {
    let text = text_arg(args, "text")?;
    if text.chars().count() > voice::LINE_MAX {
        return Err(format!(
            "a spoken line has at most {} characters; say less",
            voice::LINE_MAX
        ));
    }
    let said = |e: &&Effect| matches!(e, Effect::Say { .. });
    if stage.effects.iter().filter(said).count() >= SAY_MOST {
        return Err(format!("at most {SAY_MOST} lines are spoken in a turn"));
    }
    let project = &stage.session.project;
    let is_voice =
        |t: &&Arc<Track>| t.instrument.is_none() && t.name.eq_ignore_ascii_case(voice::TRACK);
    let track = match project.tracks.iter().find(is_voice) {
        Some(track) => track.id,
        None => {
            let add = Command::AddTrack {
                name: voice::TRACK.into(),
                role: None,
            };
            match stage_all(stage, world, vec![add])?.first() {
                Some(&Created::Track(track)) => track,
                _ => return Err("the voice track was not made".into()),
            }
        }
    };
    stage.effects.push(Effect::Say { track, text });
    Ok(json!({ "ok": true, "spoken": "once this turn is over" }))
}

/// The Producer's tools for its projects, offered where there are projects.
/// A project is always saved; checkpoints, opening, starting and
/// duplicating one happen once the turn is over.
const PROJECT_TOOLS: [&str; 4] = [
    "checkpoint_project",
    "open_project",
    "new_project",
    "duplicate_project",
];
const LIST_PROJECTS: &str = "list_projects";

pub fn project_tools() -> [ToolDef; 5] {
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
    ]
}

/// The projects there are, as rows.
fn list_projects(world: &World<'_>) -> Result<String, String> {
    let projects = world.projects.ok_or("there are no project files here")?;
    let status = projects.status();
    let history = match (status.history_enabled, &status.history_off_reason) {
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
fn project(
    stage: &mut Stage,
    world: &World<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let projects = world.projects.ok_or("there are no project files here")?;
    let effect = match name {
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

/// The tools that keep a track's sound in the library and bring one back.
const SOUND_TOOLS: [&str; 2] = ["save_sound", "load_sound"];

fn sound_tools() -> [ToolDef; 2] {
    let track = json!({ "type": "integer", "minimum": 0, "description": "Track id." });
    let text = |what: &str| json!({ "type": "string", "description": what });
    [
        read_tool(
            "save_sound",
            "Keep the sound of a track's instrument in the library, to be found and loaded again \
             in any project. It is saved once this turn is over, with this turn's changes; \
             a short phrase is rendered from the saved patch to tag its sound.",
            json!({
                "track": track,
                "name": text("A short name, e.g. Rubber bass."),
                "role": text("What it is for: bass, lead, pad, keys, kick, snare, hats, fx ..."),
                "tags": { "type": "array", "items": { "type": "string" },
                          "description": "A few words to find it by: character, genre, use." },
            }),
            &["track", "name", "role", "tags"],
        ),
        read_tool(
            "load_sound",
            "Put a sound of the library on a track: the track gets the sound's plugin and its \
             whole sound, once this turn is over. What the instrument sounded like before is \
             replaced. To keep it, use save_sound in one turn and load the replacement in a later turn.",
            json!({ "track": track, "sound": text("A sound's id from find_sounds.") }),
            &["track", "sound"],
        ),
    ]
}

/// Stage what a sound tool asks for: the library itself is touched once
/// the turn has landed.
fn sound(
    stage: &mut Stage,
    world: &World<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let track = track_arg(args)?;
    let found = stage.session.project.track(track);
    let on_track = found.ok_or_else(|| format!("there is no {track}"))?;
    let saving = name == "save_sound";
    if stage.effects.iter().any(|effect| match effect {
        Effect::SaveSound { track: pending, .. } => !saving && *pending == track,
        Effect::LoadSound { track: pending, .. } => saving && *pending == track,
        _ => false,
    }) {
        return Err(format!(
            "save_sound and load_sound on {track} need separate turns. Request the second operation in a later turn."
        ));
    }
    if saving {
        let instrument = on_track.instrument.as_ref();
        let plugin = instrument.ok_or_else(|| format!("{track} has no instrument"))?;
        let tags = args.get("tags").and_then(Value::as_array);
        let sound = Sound {
            name: text_arg(args, "name")?,
            plugin: plugin.plugin.clone(),
            role: text_arg(args, "role")?,
            tags: tags
                .into_iter()
                .flatten()
                .filter_map(|tag| Some(tag.as_str()?.trim().to_string()))
                .filter(|tag| !tag.is_empty())
                .collect(),
            author: stage.author.to_string(),
        };
        stage.effects.push(Effect::SaveSound { track, sound });
        return Ok(json!({ "ok": true, "saved": "once this turn is over" }));
    }
    let id = text_arg(args, "sound")?;
    let known = world.sounds.iter().find(|(known, _)| *known == id);
    let (_, sound) =
        known.ok_or_else(|| format!("there is no sound {id}; find_sounds lists them"))?;
    let plugin = Some(sound.plugin.clone());
    // Off and on again: the instrument starts without the values set by
    // hand, which would otherwise be put on top of the loaded sound.
    let swap = vec![
        Command::SetInstrument {
            track,
            plugin: None,
        },
        Command::SetInstrument { track, plugin },
    ];
    stage_all(stage, world, swap)?;
    stage.effects.push(Effect::LoadSound {
        track,
        plugin: sound.plugin.clone(),
        id,
    });
    Ok(json!({ "ok": true, "loads": "once this turn is over" }))
}
/// How a player's copy of the project marks the tracks it may not write.
const SOMEONE_ELSE: &str = "someone else";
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
    pub device_dir: &'a std::path::Path,
    /// The parameters of `plugin` running on a track, if it runs there.
    pub params: &'a dyn Fn(TrackId, &str) -> Option<Arc<Parameters>>,
    /// The players in the band right now, by name.
    pub players: &'a [String],
    /// The last seconds that sounded at a point of the mix, and how long a
    /// bar lasted at the tempo they played.
    pub listen: &'a dyn Fn(ListenPoint, f32) -> Result<(Listened, f32), String>,
    /// The parameters of an insert, if its plugin runs.
    pub insert_params: &'a dyn Fn(InsertId) -> Option<Arc<Parameters>>,
    /// The sound library, by id.
    pub sounds: &'a [(String, Sound)],
    /// Saving and opening projects by name, where there are projects.
    pub projects: Option<&'a crate::projects::Handle>,
}

/// Whose turn a stage belongs to: it decides which tools exist and which
/// tracks may be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Producer,
    Player,
}

/// Something a Producer turn decided about the band.  It takes effect when
/// the turn's transaction has been applied.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Device(StagedDeviceChange),
    Dismiss {
        name: String,
    },
    /// The next section: its scene, and what each player should write.
    Plan {
        scene: SceneId,
        briefs: Vec<(String, String)>,
    },
    /// Keep the sound of a track's instrument in the library.
    SaveSound {
        track: TrackId,
        sound: Sound,
    },
    /// Put a sound of the library into `plugin` on a track, once it runs.
    LoadSound {
        track: TrackId,
        plugin: String,
        id: String,
    },
    /// Speak a line on the voice track.
    Say {
        track: TrackId,
        text: String,
    },
    /// Name the project as it stands as the checkpoint `name`.
    CheckpointProject {
        name: String,
    },
    /// Open the project `name` in place of this one.
    OpenProject {
        name: String,
    },
    /// Start an empty project in place of this one.
    NewProject,
    /// Copy this project as `name` and go on in the copy.
    DuplicateProject {
        name: String,
    },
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
    pub scope: Scope,
    /// What the turn decided about the band.
    pub effects: Vec<Effect>,
    /// The scene a player is writing its part for, if this is such a turn.
    pub scene: Option<SceneId>,
}

impl Stage {
    /// A stage for the Producer.
    pub fn new(session: Session, author: Author) -> Stage {
        Stage {
            session,
            author,
            cmds: Vec::new(),
            created: Vec::new(),
            refused: 0,
            scope: Scope::Producer,
            effects: Vec::new(),
            scene: None,
        }
    }

    /// A stage for the player `name`.  On its copy every track that is not
    /// its own belongs to "someone else", so the ordinary ownership check
    /// refuses any write outside its tracks; what it stages can therefore
    /// only ever touch its own.
    pub fn for_player(mut session: Session, name: &str) -> Stage {
        for track in &mut session.project.tracks {
            if track.owner.as_deref() != Some(name) {
                *track = Arc::new(Track {
                    owner: Some(SOMEONE_ELSE.into()),
                    ..Track::clone(track)
                });
            }
        }
        Stage {
            scope: Scope::Player,
            ..Stage::new(session, Author::Agent(name.into()))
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

/// The tools shared by the Producer and players.
fn shared_tools() -> Vec<ToolDef> {
    let track = json!({ "type": "integer", "minimum": 0, "description": "Track id." });
    let query = json!({
        "type": ["string", "null"],
        "description": "Words that must all occur in a row, or null for everything."
    });
    let mut tools = vec![
        ToolDef {
            name: "list_device_parameters".into(),
            description: "Discover hardware profile IDs or search one profile's named parameters, ranges and review requirements.".into(),
            parameters: schemars::schema_for!(DeviceQuery).to_value(),
        },
        ToolDef {
            name: "device_param_set".into(),
            description: "Set a named hardware device parameter on a writable track's MIDI output when the turn lands.".into(),
            parameters: schemars::schema_for!(NamedDeviceChange).to_value(),
        },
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
            "listen",
            "What a track, a bus or the whole mix sounds like right now, measured over the last \
             seconds: level, balance across frequency bands, stereo, notes, rhythm. Use it when \
             the request is about sound or balance. You hear what plays now, not this turn's \
             changes: those sound once the turn is over. Give a track or a bus; null for both \
             is the master.",
            json!({
                "track": { "type": ["integer", "null"], "minimum": 0, "description": "Track id." },
                "bus": { "type": ["integer", "null"], "minimum": 0, "description": "Bus id." },
                "seconds": { "type": "number", "minimum": 1, "maximum": 8,
                             "description": "How far back to listen; 4 suits most questions." },
            }),
            &["track", "bus", "seconds"],
        ),
        read_tool(
            "find_styles",
            "What a genre asks for: tempo, key, the tracks and effects of a typical line-up, \
             its character and a bar to start from. Words pick styles (e.g. dub techno); null \
             lists the styles there are.",
            json!({ "query": query }),
            &["query"],
        ),
        read_tool(
            "find_sounds",
            "Sounds kept in the library on this machine: id, name, plugin, role and tags. \
             load_sound takes the id.",
            json!({ "query": query }),
            &["query"],
        ),
        read_tool(
            "list_plugins",
            "Plugins installed on this machine. A row's key is what set_instrument takes.",
            json!({ "query": query }),
            &["query"],
        ),
        read_tool(
            "list_params",
            "Parameters of the instrument running on a track, or of an insert: id, name, range, \
             steps and current value, in the plugin's own units. set_param (for an instrument) \
             and set_insert_param take the id. Give a track or an insert.",
            json!({
                "track": { "type": ["integer", "null"], "minimum": 0, "description": "Track id." },
                "insert": { "type": ["integer", "null"], "minimum": 0, "description": "Insert id." },
                "query": query,
            }),
            &["track", "insert", "query"],
        ),
    ];
    tools.extend(sound_tools());
    tools
}

fn command_tools(offered: impl Fn(&str) -> bool) -> impl Iterator<Item = ToolDef> {
    COMMAND_TOOLS
        .iter()
        .filter(move |(name, _)| offered(name))
        .map(|(name, tool)| ToolDef {
            name: name.clone(),
            description: tool.description.clone(),
            parameters: Value::Object(tool.parameters.clone()),
        })
}

/// The Producer's tools: the read tools, the band tools, then every command
/// but the user-only ones, in the catalog's (alphabetical) order so the list
/// is the same bytes on every call and the provider can cache it.
pub fn producer_tools() -> Vec<ToolDef> {
    let text = |what: &str| json!({ "type": "string", "description": what });
    let mut tools = shared_tools();
    tools.extend([
        read_tool(
            "hire_player",
            "Add a player to the band and give it tracks. From then on only that player \
             writes those tracks' clips, notes and sound; you still plan, launch and arrange.",
            json!({
                "name": text("A short unique name, e.g. Drummer."),
                "tracks": { "type": "array", "items": { "type": "integer", "minimum": 0 },
                            "description": "Ids of tracks that have no owner yet." },
                "style": text("How this player plays, in a sentence."),
            }),
            &["name", "tracks", "style"],
        ),
        read_tool(
            "dismiss_player",
            "Remove a player from the band. Its tracks keep their clips and have no owner again.",
            json!({ "name": text("The player's name.") }),
            &["name"],
        ),
        read_tool(
            "plan_section",
            "Say what the next section of the jam is: the scene it will play (make it with \
             add_scene first) and what each player should write for it. Call it once.",
            json!({
                "scene": { "type": "integer", "minimum": 0, "description": "The next scene's id." },
                "briefs": { "type": "array", "items": {
                    "type": "object",
                    "properties": {
                        "player": text("A player's name."),
                        "task": text("What to write for this section, in a sentence or two."),
                    },
                    "required": ["player", "task"],
                    "additionalProperties": false,
                }},
            }),
            &["scene", "briefs"],
        ),
    ]);
    tools.extend(command_tools(|name| !USER_ONLY.contains(&name)));
    tools
}

/// A player's tools: it reads everything and writes its own part.
pub fn player_tools() -> Vec<ToolDef> {
    let mut tools = shared_tools();
    let add_clip = &COMMAND_TOOLS["add_clip"].parameters["properties"];
    tools.push(read_tool(
        WRITE_PART,
        "Write your part for the next section in one call: a new clip on your track with \
         these notes, put into the section's scene. Returns the clip's id.",
        json!({
            "track": add_clip["track"],
            "name": { "type": "string", "description": "A short name for the clip." },
            "bars": { "type": "integer", "minimum": 1, "maximum": 8,
                      "description": "Length of the loop in bars; short loops are fine." },
            "notes": add_clip["notes"],
        }),
        &["track", "name", "bars", "notes"],
    ));
    tools.extend(command_tools(|name| PLAYER_COMMANDS.contains(&name)));
    tools
}

pub(super) fn matches(row: &str, query: Option<&str>) -> bool {
    let row = row.to_lowercase();
    query
        .unwrap_or("")
        .split_whitespace()
        .all(|word| row.contains(&word.to_lowercase()))
}

/// At most [`LIST_ROWS`] rows, and a note when more matched.
pub(super) fn listing(rows: Vec<String>, what: &str) -> String {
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
        LIST_PROJECTS if stage.scope == Scope::Producer && !args.is_empty() => {
            Err(format!("{name} takes no arguments"))
        }
        LIST_PROJECTS if stage.scope == Scope::Producer => list_projects(world),
        "get_track" => track_arg(args).and_then(|id| match project.track(id) {
            Some(_) => Ok(summarize(project, perf, Some(id))),
            None => Err(format!("there is no {id}")),
        }),
        "listen" => listen(stage, world, args),
        "find_styles" => Ok(crate::llm::styles::StyleCatalog::get().find(query)),
        "find_sounds" => Ok(listing(
            sounds::rows(world.sounds, world.plugins, query),
            "sounds",
        )),
        "list_device_parameters" => {
            serde_json::from_value::<DeviceQuery>(Value::Object(args.clone()))
                .map_err(|e| e.to_string())
                .and_then(|args| {
                    device_control::list_device_parameters(
                        world.device_dir,
                        args.device.as_deref(),
                        args.query.as_deref(),
                    )
                })
        }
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
        "list_params" => bank_of(project, world, args).map(|bank| {
            let rows = bank
                .info
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let steps = if p.steps > 0 {
                        format!(", {} steps", p.steps)
                    } else {
                        String::new()
                    };
                    let group = if p.group.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", p.group)
                    };
                    format!(
                        "{}  {}{group}: {}..{}{steps}, now {} {}",
                        p.id,
                        p.name,
                        p.min,
                        p.max,
                        bank.value(i),
                        p.unit
                    )
                })
                .filter(|row| matches(row, query))
                .collect();
            listing(rows, "parameters")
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

/// Stage `cmds` together: all of them, or none and the reason.
fn stage_all(
    stage: &mut Stage,
    world: &World<'_>,
    cmds: Vec<Command>,
) -> Result<Vec<Created>, String> {
    let mut session = stage.session.clone();
    let mut created = Vec::new();
    for cmd in &cmds {
        check_world(stage, world, cmd)?;
        // `apply` consumes the session; the clone shares the project's data.
        let (next, made) =
            apply(session, cmd, &stage.author, 0).map_err(|refusal| match refusal {
                Refusal::NotYours { track, owner } if owner == SOMEONE_ELSE => {
                    format!("{track} is not yours: you write only your own tracks")
                }
                other => other.to_string(),
            })?;
        session = next;
        created.extend(made);
    }
    stage.session = session;
    stage.cmds.extend(cmds);
    stage.created.extend(created.iter().copied());
    Ok(created)
}

/// Fields of a command that hold the id of a track, clip, scene, insert,
/// bus, route or marker.  All of them come from one counter, so an id names
/// one thing only.
const ID_FIELDS: [&str; 7] = ["bus", "clip", "insert", "marker", "route", "scene", "track"];

fn id_of(created: &Created) -> Option<u64> {
    let value = serde_json::to_value(created).ok()?;
    value.as_object()?.values().next()?.as_u64()
}

fn remap(value: &mut Value, ids: &BTreeMap<u64, u64>) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                match field.as_u64().and_then(|old| ids.get(&old)) {
                    Some(new) if ID_FIELDS.contains(&name.as_str()) => *field = json!(new),
                    _ => remap(field, ids),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| remap(item, ids)),
        _ => {}
    }
}

/// Stage a finished turn again on `fresh`, a newer copy of the session.
///
/// Ids come from a counter, so turns prepared at the same time hand out the
/// same ones, and whoever lands second would name the wrong things.  Here
/// every command is applied again in order; whenever one creates something,
/// its old id (from `created`, in order) is mapped to the new one, and later
/// commands are rewritten through that map.  Returns the stage holding the
/// rewritten turn, and the map for anything else that kept an old id.
pub fn replay(
    mut fresh: Stage,
    world: &World<'_>,
    cmds: &[Command],
    created: &[Created],
) -> Result<(Stage, BTreeMap<u64, u64>), String> {
    let mut ids = BTreeMap::new();
    let mut old = created.iter();
    for cmd in cmds {
        let mut value = serde_json::to_value(cmd).map_err(|e| e.to_string())?;
        remap(&mut value, &ids);
        let cmd: Command = serde_json::from_value(value).map_err(|e| e.to_string())?;
        for new in stage_all(&mut fresh, world, vec![cmd])? {
            if let (Some(old), Some(new)) = (old.next().and_then(id_of), id_of(&new)) {
                ids.insert(old, new);
            }
        }
    }
    Ok((fresh, ids))
}

fn text_arg(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    match args.get(key).and_then(Value::as_str).map(str::trim) {
        Some(text) if !text.is_empty() => Ok(text.to_string()),
        _ => Err(format!("{key} must be a non-empty string")),
    }
}

/// The Producer's band tools.
fn band(
    stage: &mut Stage,
    world: &World<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    match name {
        "hire_player" => {
            let player = text_arg(args, "name")?;
            let tracks: Vec<TrackId> = args
                .get("tracks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|id| {
                    id.as_u64()
                        .and_then(|id| u32::try_from(id).ok())
                        .map(TrackId)
                })
                .collect();
            // The band as this turn has made it so far.
            let give = crate::agent::jam::hire(
                &stage.session.project,
                &player,
                &tracks,
                text_arg(args, "style").ok(),
            )?;
            stage_all(stage, world, give)?;
            Ok(json!({ "ok": true }))
        }
        "dismiss_player" => {
            let player = text_arg(args, "name")?;
            if !world.players.contains(&player) {
                return Err(format!("there is no player {player}"));
            }
            stage.effects.push(Effect::Dismiss { name: player });
            Ok(json!({ "ok": true }))
        }
        "plan_section" => {
            let scene = args
                .get("scene")
                .and_then(Value::as_u64)
                .and_then(|id| u32::try_from(id).ok())
                .map(SceneId)
                .filter(|id| stage.session.project.scene(*id).is_some())
                .ok_or("scene must be the id of a scene; make one with add_scene first")?;
            let mut briefs = Vec::new();
            for brief in args
                .get("briefs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let brief = brief.as_object().ok_or("each brief is an object")?;
                let player = text_arg(brief, "player")?;
                if !world.players.contains(&player) {
                    return Err(format!(
                        "there is no player {player}; the band is: {}",
                        world.players.join(", ")
                    ));
                }
                briefs.push((player, text_arg(brief, "task")?));
            }
            stage.effects.retain(|e| !matches!(e, Effect::Plan { .. }));
            stage.effects.push(Effect::Plan { scene, briefs });
            Ok(json!({ "ok": true }))
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

/// A player's part for the section being written: a clip and its cell in
/// the scene, both or neither.
fn write_part(
    stage: &mut Stage,
    world: &World<'_>,
    mut args: Map<String, Value>,
) -> Result<Value, String> {
    let scene = stage
        .scene
        .ok_or("no section is being written right now; edit your playing clip instead")?;
    let track = track_arg(&args)?;
    args.insert("launch".into(), Value::Null);
    let add = from_named("add_clip", args)?;
    let before = (stage.session.clone(), stage.cmds.len(), stage.created.len());
    let created = stage_all(stage, world, vec![add])?;
    let Some(&Created::Clip(clip)) = created.first() else {
        return Err("the clip was not created".into());
    };
    let cell = Command::SetSceneClip {
        scene,
        track,
        clip: Some(clip),
    };
    if let Err(reason) = stage_all(stage, world, vec![cell]) {
        // The clip without its cell would never be heard: take it back.
        stage.session = before.0;
        stage.cmds.truncate(before.1);
        stage.created.truncate(before.2);
        return Err(reason);
    }
    Ok(json!({ "ok": true, "created": Created::Clip(clip) }))
}

fn write(
    stage: &mut Stage,
    world: &World<'_>,
    name: &str,
    args: Map<String, Value>,
) -> Result<Value, String> {
    if USER_ONLY.contains(&name) {
        return Err("only the user may lock, unlock, route MIDI and bind controllers".into());
    }
    let replaces = |e: &Effect| {
        matches!(
            e,
            Effect::OpenProject { .. } | Effect::NewProject | Effect::DuplicateProject { .. }
        )
    };
    if stage.effects.iter().any(replaces) {
        return Err("this turn already replaces the project: nothing follows that".into());
    }
    if name == "device_param_set" {
        let change: NamedDeviceChange =
            serde_json::from_value(Value::Object(args)).map_err(|e| e.to_string())?;
        let staged = change.stage(&stage.session, &stage.author, stage.scope, world.device_dir)?;
        stage.effects.push(Effect::Device(staged));
        return Ok(json!({ "staged": true }));
    }
    match stage.scope {
        Scope::Producer if BAND_TOOLS.contains(&name) => return band(stage, world, name, &args),
        Scope::Player if name == WRITE_PART => return write_part(stage, world, args),
        _ if SOUND_TOOLS.contains(&name) => return sound(stage, world, name, &args),
        Scope::Producer if name == SAY => return say(stage, world, &args),
        Scope::Producer if PROJECT_TOOLS.contains(&name) => {
            return project(stage, world, name, &args);
        }
        Scope::Player if !PLAYER_COMMANDS.contains(&name) => {
            return Err(format!(
                "{name} is not a player's tool: you write your own clips, notes and sound"
            ));
        }
        _ => {}
    }
    let created = stage_all(stage, world, vec![from_named(name, args)?])?;
    Ok(match created.first() {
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
