//! Staging a finished turn again on a newer copy of the session, with the
//! ids it made rewritten.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Stage, World, stage_all};
use crate::command::{Command, Created};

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
