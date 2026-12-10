//! The project's MIDI routes.  They are the studio's wiring, so only the
//! user, the API and MCP change them, never an agent.

use super::{Author, Command, Created, Refusal};
use crate::model::Project;
use crate::model::routing::{Route, RouteId};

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
        _ => unreachable!("not one of the routes' commands: {cmd:?}"),
    }
    Ok((project, created))
}
