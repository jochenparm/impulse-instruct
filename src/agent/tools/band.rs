//! The Producer's band tools: hiring and dismissing players, and planning
//! the jam's next section.

use serde_json::{Map, Value, json};

use super::{Effect, Stage, World, stage_all, text_arg};
use crate::model::{SceneId, TrackId};

/// The tools only the Producer has, which change who plays rather than the
/// project.
pub(super) const BAND_TOOLS: [&str; 3] = ["hire_player", "dismiss_player", "plan_section"];

/// The Producer's band tools.
pub(super) fn band(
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
            stage
                .effects
                .push(Effect::Dismiss(crate::agent::jam::Dismissal::new(
                    &stage.session.project,
                    &player,
                )));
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
