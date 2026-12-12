//! The sound tools: keeping a track's sound in the library and putting
//! one back, both carried out once the turn has landed.

use serde_json::{Map, Value, json};

use super::{Effect, Stage, World, read_tool, stage_all, text_arg, track_arg};
use crate::agent::sounds::Sound;
use crate::command::Command;
use crate::llm::chat::ToolDef;

/// The tools that keep a track's sound in the library and bring one back.
pub(super) const SOUND_TOOLS: [&str; 2] = ["save_sound", "load_sound"];

pub(super) fn sound_tools() -> [ToolDef; 2] {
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
pub(super) fn sound(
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
        stage.effects.push(Effect::SaveSound {
            track,
            instance: Some(plugin.instance()),
            sound,
        });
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
