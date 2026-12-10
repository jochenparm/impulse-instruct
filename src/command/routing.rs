//! The project's MIDI routes and controller bindings.  They are the
//! studio's wiring, so only the user, the API and MCP change them, never an
//! agent.

use super::{Author, Command, Created, Refusal};
use crate::model::Project;
use crate::model::routing::{Binding, BindingId, Route, RouteId};

fn invalid<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Invalid(why.into()))
}

fn route_mut(project: &mut Project, id: RouteId) -> Result<&mut Route, Refusal> {
    match project.routes.iter_mut().find(|r| r.id == id) {
        Some(route) => Ok(route),
        None => invalid(format!("there is no {id}")),
    }
}

pub(super) fn apply(
    mut project: Project,
    cmd: &Command,
    author: &Author,
) -> Result<(Project, Option<Created>), Refusal> {
    if let Author::Agent(name) = author {
        return invalid(format!(
            "{name} may not change MIDI routes: they are the studio's wiring"
        ));
    }
    let mut created = None;
    match cmd {
        Command::AddRoute { from, to, rules } => {
            let id = RouteId(project.next_id);
            let route = Route {
                id,
                from: from.clone(),
                to: to.clone(),
                rules: rules.clone().unwrap_or_default(),
                enabled: true,
            };
            route.check().map_err(Refusal::Invalid)?;
            project.next_id += 1;
            project.routes.push(route);
            created = Some(Created::Route(id));
        }
        Command::RemoveRoute { route } => {
            let before = project.routes.len();
            project.routes.retain(|r| r.id != *route);
            if project.routes.len() == before {
                return invalid(format!("there is no {route}"));
            }
        }
        Command::SetRoute {
            route,
            rules,
            enabled,
        } => {
            let r = route_mut(&mut project, *route)?;
            if let Some(rules) = rules {
                r.rules = rules.clone();
            }
            if let Some(enabled) = enabled {
                r.enabled = *enabled;
            }
            r.check().map_err(Refusal::Invalid)?;
        }
        Command::Bind {
            from,
            when,
            track,
            target,
        } => {
            let t = project.track(*track).ok_or(Refusal::NoTrack(*track))?;
            if let Some(insert) = target.insert
                && !t.inserts.iter().any(|i| i.id == insert)
            {
                return invalid(format!("{insert} is not on {track}"));
            }
            let id = BindingId(project.next_id);
            let binding = Binding {
                id,
                from: from.clone(),
                when: when.clone(),
                track: *track,
                target: *target,
            };
            binding.check().map_err(Refusal::Invalid)?;
            project.next_id += 1;
            project.bindings.push(binding);
            created = Some(Created::Binding(id));
        }
        Command::Unbind { binding } => {
            let before = project.bindings.len();
            project.bindings.retain(|b| b.id != *binding);
            if project.bindings.len() == before {
                return invalid(format!("there is no {binding}"));
            }
        }
        _ => unreachable!("not one of the routes' commands: {cmd:?}"),
    }
    Ok((project, created))
}
