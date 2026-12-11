//! What is known about a plugin: the parameters worth reaching for, grouped
//! and explained in plain words.
//!
//! A plugin tells the app only names and ranges, and a big synthesizer has
//! hundreds of parameters.  The first time one runs here a model reads the
//! whole list once and writes a [`Profile`]; it is kept in
//! `~/.kapellmeister/profiles/` as a file the user may edit, shown to agents
//! at the start of a turn, and never written by a model again.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use km_ipc::wire::ParamInfo;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};

use crate::engine::params::Parameters;
use crate::llm::chat::{ChatBackend, Item, Request, Stop, ToolDef};
use crate::llm::tool_schema::strictify;

/// Parameters a model is shown in one call.
pub const CHUNK: usize = 800;
/// Parameters a profile should hold when one call sees the whole plugin.
const WANTED: usize = 40;
/// The group for parameters the user moved that no profile mentioned.
pub const MOVED: &str = "Moved by you";
/// Who a model is asked for to write a profile.
pub const WRITER: &str = "Profile writer";
const TOOL: &str = "write_profile";
const SYSTEM: &str = "You are shown every parameter of an audio plugin as the plugin reports it: \
id, group, name, range, steps, default. Choose the parameters a producer reaches for first when \
shaping this plugin's sound, and group them by role (for a synthesizer: oscillators, filter, \
envelopes, modulation, effects, output; for an effect: its main controls). For each one write one \
short plain sentence saying what it does to the sound. Where several layers, scenes or voices \
repeat the same controls, take the first. Skip MIDI controller placeholders and anything whose \
purpose its name does not tell. Use only ids from the list. Begin with a summary of one or two \
sentences: what the plugin is and how its sound is built. Call write_profile exactly once.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// The plugin's key in the registry, `<format>:<id>`.
    pub plugin: String,
    pub name: String,
    pub summary: String,
    pub groups: Vec<Group>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub role: String,
    pub params: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// The plugin's own parameter id: what `set_param` takes.
    pub id: u32,
    pub name: String,
    /// What it does to the sound.
    #[serde(default)]
    pub what: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Written {
    /// What the plugin is and how its sound is built.
    summary: String,
    groups: Vec<WrittenGroup>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WrittenGroup {
    /// For example "Filter".
    role: String,
    params: Vec<WrittenParam>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WrittenParam {
    id: u32,
    /// One short sentence: what it does to the sound.
    what: String,
}

/// The parameters worth showing a model: named, and no placeholder.
pub fn worth(params: &[ParamInfo]) -> Vec<&ParamInfo> {
    let placeholder = |name: &str| {
        let name = name.trim().to_lowercase();
        name.is_empty()
            || name == "-"
            || ["midi cc", "cc ", "cc#", "unused", "reserved"]
                .iter()
                .any(|start| name.starts_with(start))
    };
    params.iter().filter(|p| !placeholder(&p.name)).collect()
}

/// One line per parameter, as the model reads them.
pub fn listing(params: &[&ParamInfo]) -> String {
    let mut out = String::from("id | group | name | range | steps | default\n");
    for p in params {
        let unit = if p.unit.is_empty() {
            String::new()
        } else {
            format!(" {}", p.unit)
        };
        let steps = match p.steps {
            0 => "continuous".to_string(),
            n => n.to_string(),
        };
        out += &format!(
            "{} | {} | {} | {}..{}{unit} | {steps} | {}\n",
            p.id, p.group, p.name, p.min, p.max, p.default
        );
    }
    out
}

fn tool() -> ToolDef {
    let schema = SchemaSettings::draft2020_12()
        .with(|s| s.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<Written>()
        .to_value();
    ToolDef {
        name: TOOL.into(),
        description: "Hand in the profile: a summary and the chosen parameters by role.".into(),
        parameters: strictify(schema),
    }
}

/// Have a model write the profile of `plugin` from its parameters: one call
/// for every [`CHUNK`] of them.  What comes back is checked against the
/// plugin: an id it does not have is dropped, and names are the plugin's.
pub fn write_profile(
    backend: &mut dyn ChatBackend,
    plugin: &str,
    name: &str,
    params: &[ParamInfo],
) -> Result<Profile, String> {
    let shown = worth(params);
    if shown.is_empty() {
        return Err("it has no parameters to describe".into());
    }
    let tools = [tool()];
    let chunks: Vec<&[&ParamInfo]> = shown.chunks(CHUNK).collect();
    let each = (WANTED / chunks.len()).max(8);
    let mut profile = Profile {
        plugin: plugin.into(),
        name: name.into(),
        summary: String::new(),
        groups: Vec::new(),
    };
    for chunk in chunks {
        let items = [Item::User(format!(
            "Plugin: {name}\nChoose at most {each} parameters.\n\n{}",
            listing(chunk)
        ))];
        let reply = backend
            .round(&Request {
                system: SYSTEM,
                tools: &tools,
                items: &items,
                max_output_tokens: 6000,
            })
            .map_err(|e| e.to_string())?;
        let call = match reply.calls.as_slice() {
            [call] if reply.stop == Stop::ToolUse && call.name == TOOL => call,
            _ => {
                return Err(format!(
                    "the model did not hand in a profile ({:?})",
                    reply.stop
                ));
            }
        };
        let written = Written::deserialize(&call.args).map_err(|e| format!("{TOOL}: {e}"))?;
        if profile.summary.is_empty() {
            profile.summary = written.summary.trim().to_string();
        }
        for group in written.groups {
            for param in group.params {
                let known = chunk.iter().find(|p| p.id == param.id);
                let taken = profile.groups.iter().flat_map(|g| &g.params);
                let (Some(known), false) = (known, taken.clone().any(|e| e.id == param.id)) else {
                    continue;
                };
                let entry = Entry {
                    id: known.id,
                    name: known.name.clone(),
                    what: param.what.trim().to_string(),
                };
                let role = group.role.trim();
                match profile
                    .groups
                    .iter_mut()
                    .find(|g| g.role.eq_ignore_ascii_case(role))
                {
                    Some(group) => group.params.push(entry),
                    None => profile.groups.push(Group {
                        role: role.to_string(),
                        params: vec![entry],
                    }),
                }
            }
        }
    }
    if profile.groups.is_empty() {
        return Err("the model named no parameter this plugin has".into());
    }
    Ok(profile)
}

/// A profile as an agent reads it.  `live` adds each parameter's range.
pub fn render(profile: &Profile, live: Option<&[ParamInfo]>) -> String {
    let mut out = format!(
        "{} ({}): {}\n",
        profile.name, profile.plugin, profile.summary
    );
    for group in &profile.groups {
        out += &format!("  {}:\n", group.role);
        for entry in &group.params {
            // Most plugins report plain 0..1: only another range is worth its tokens.
            let range = live
                .and_then(|params| params.iter().find(|p| p.id == entry.id))
                .filter(|p| (p.min, p.max, p.unit.as_str()) != (0.0, 1.0, ""))
                .map(|p| format!(" [{}..{}{}]", p.min, p.max, unit(&p.unit)))
                .unwrap_or_default();
            let what = match entry.what.as_str() {
                "" => String::new(),
                what => format!(": {what}"),
            };
            out += &format!("    {} {}{range}{what}\n", entry.id, entry.name);
        }
    }
    out
}

fn unit(unit: &str) -> String {
    match unit {
        "" => String::new(),
        unit => format!(" {unit}"),
    }
}

/// What agents are told about the plugins they can reach in a turn: the
/// profiles there are, each plugin once.  Empty when none is known.
pub fn notes(plugins: &[(String, Option<Arc<Parameters>>)], profiles: &Profiles) -> String {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = String::new();
    for (plugin, live) in plugins {
        if seen.contains(&plugin.as_str()) {
            continue;
        }
        seen.push(plugin);
        if let Some(profile) = profiles.load(plugin) {
            out += &render(&profile, live.as_deref().map(|bank| bank.info.as_slice()));
        }
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "\n\nWhat is known about the plugins here (the number before a name is the parameter id; \
         a parameter runs from 0 to 1 unless a range is given; list_params finds the rest and \
         shows current values):\n{}",
        out.trim_end()
    )
}

/// The plugin and parameter a log line of the user's is about, when it says
/// that a parameter of an instrument was set.
pub fn moved(line: &str) -> Option<(&str, u32)> {
    let (plugin, rest) = line.strip_prefix("set ")?.split_once(" parameter ")?;
    let id = rest.split(' ').next()?.parse().ok()?;
    Some((plugin, id))
}

/// The profiles on disk.
#[derive(Clone)]
pub struct Profiles {
    dir: PathBuf,
}

impl Profiles {
    /// The profiles kept under `home` (`~/.kapellmeister`).
    pub fn at(home: &Path) -> Profiles {
        Profiles {
            dir: home.join("profiles"),
        }
    }

    pub fn path(&self, plugin: &str) -> PathBuf {
        let name: String = plugin
            .chars()
            .map(|c| match c {
                c if c.is_ascii_alphanumeric() || "._-".contains(c) => c,
                _ => '_',
            })
            .collect();
        self.dir.join(format!("{name}.json"))
    }

    /// Whether a file exists for `plugin`, readable or not: a model never
    /// writes over one.
    pub fn has(&self, plugin: &str) -> bool {
        self.path(plugin).exists()
    }

    pub fn load(&self, plugin: &str) -> Option<Profile> {
        let text = std::fs::read_to_string(self.path(plugin)).ok()?;
        serde_json::from_str(&text)
            .map_err(|e| log::warn!("profile of {plugin}: {e}"))
            .ok()
    }

    /// Keep a newly written profile.  An existing file stays as it is.
    pub fn save_new(&self, profile: &Profile) -> Result<PathBuf, String> {
        self.write(profile, false)
    }

    fn write(&self, profile: &Profile, replace: bool) -> Result<PathBuf, String> {
        let path = self.path(&profile.plugin);
        let bytes = serde_json::to_vec_pretty(profile).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        crate::paths::write_file(&path, &bytes, replace)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }

    /// The user moved parameter `id` of `plugin` by hand: if its profile
    /// does not mention it, add it under [`MOVED`].  Says whether it did.
    pub fn touch(&self, plugin: &str, id: u32, name: &str) -> bool {
        let Some(mut profile) = self.load(plugin) else {
            return false;
        };
        if profile
            .groups
            .iter()
            .flat_map(|g| &g.params)
            .any(|e| e.id == id)
        {
            return false;
        }
        let entry = Entry {
            id,
            name: name.to_string(),
            what: String::new(),
        };
        match profile.groups.iter_mut().find(|g| g.role == MOVED) {
            Some(group) => group.params.push(entry),
            None => profile.groups.push(Group {
                role: MOVED.into(),
                params: vec![entry],
            }),
        }
        self.write(&profile, true)
            .map_err(|e| log::warn!("profile of {plugin}: {e}"))
            .is_ok()
    }
}
