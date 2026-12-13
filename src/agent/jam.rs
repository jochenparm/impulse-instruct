//! The jam: what each kind of turn is told, and what the band is.
//!
//! The band is not kept anywhere but in the project: a player is a name
//! that owns tracks.  [`schedule`](super::schedule) decides when each agent
//! works; this module says what it is asked and judges the result.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, OnceLock};

use crate::command::digest::{LogEntry, summarize};
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor::{Shared, View};
use crate::engine::params::Parameters;
use crate::model::{Meter, Project, SceneId, Track, TrackId};

use super::PRODUCER;
use super::schedule::{JamState, Next};

/// [`Jam::due`] while the section is held: no line is due.
pub(super) const HELD: u32 = u32::MAX;

/// What a section is assumed to cost before one has been paid for, in
/// dollars: the jam stops while this much is still left of the budget.
pub const SECTION_RESERVE_USD: f64 = 0.02;

/// A change to the section presently sounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjustment {
    Extend,
    Hold(bool),
}

/// The current section and the one that will follow, if a scene is known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sections {
    pub current: Option<SceneId>,
    pub start_bar: u32,
    pub held: bool,
    /// A launch already sent to the conductor can no longer be postponed.
    pub can_adjust: bool,
    pub next: Option<SceneId>,
    /// Absolute bar, counted from zero, where the next section starts.
    pub switch_bar: u32,
    pub owed: Vec<String>,
}

/// A switch that the scheduler has requested ahead of the actual bar line.
#[derive(Debug)]
pub(super) struct Launch {
    pub scene: SceneId,
    pub start_bar: u32,
    pub bar: u32,
    pub owed: Vec<String>,
    /// Filled when the conductor answers: the actual tick, or None on refusal.
    pub landing: Arc<OnceLock<Option<u64>>>,
}

/// A running jam.
#[derive(Debug, Default)]
pub struct Jam {
    /// The project it runs in ([`crate::conductor::View::epoch`]).
    pub(super) epoch: u64,
    /// Shared by this run's workers and their queued conductor transactions.
    pub(super) stopped: Arc<AtomicBool>,
    pub state: JamState,
    pub(super) current_scene: Option<SceneId>,
    pub(super) launching: Option<Launch>,
    /// The bar line the playing section ends on, read by the turns that
    /// work towards it. An extension moves it; a launch gives the next
    /// section a new one, so a turn for a section that has started finds
    /// its bar line passed.
    pub due: Arc<AtomicU32>,
    /// The scene the next section will play, once planned.
    pub next_scene: Option<SceneId>,
    /// What each player was asked to write for it.
    pub briefs: BTreeMap<String, String>,
    /// Turns that failed in a row.
    pub failures: u32,
}

impl Jam {
    pub(super) fn adjust(&mut self, start: u32, bar: u32, action: Adjustment) {
        if self.launching.is_some() || self.state.section_start != start {
            return;
        }
        let state = &mut self.state;
        match action {
            Adjustment::Extend if !state.held => {
                state.section_bars = state.section_bars.saturating_add(4);
            }
            Adjustment::Hold(hold) if state.held != hold => {
                state.held = hold;
                if !hold {
                    // Give a late release a real future boundary.
                    state.section_bars = state
                        .section_bars
                        .max(bar.saturating_sub(start).saturating_add(1));
                }
            }
            _ => return,
        }
        self.update_due();
    }

    pub(super) fn update_due(&self) {
        self.due.store(
            if self.state.held {
                HELD
            } else {
                self.state.switch_bar()
            },
            std::sync::atomic::Ordering::Release,
        );
    }

    pub(super) fn owed(&self) -> &[String] {
        match &self.state.next {
            Next::Planned { owed } => owed,
            _ => &[],
        }
    }

    /// `bars` gives the bars as they sound at a tick: a launch lands on the
    /// grid of its own bar line.
    pub(super) fn sections<'a>(
        &mut self,
        project: &Project,
        bars: impl Fn(f64) -> Meter<'a>,
        playing: bool,
        tick: f64,
    ) -> Sections {
        if let Some(launch) = &self.launching {
            match launch.landing.get() {
                Some(Some(at)) if !playing || tick >= *at as f64 => {
                    self.current_scene = Some(launch.scene);
                }
                Some(None) => {}
                landing => {
                    let switch_bar = match landing {
                        Some(Some(at)) => {
                            bars(*at as f64).bar_of(*at).min(u64::from(u32::MAX)) as u32
                        }
                        _ => launch.bar,
                    };
                    return Sections {
                        current: self.current_scene,
                        start_bar: launch.start_bar,
                        held: false,
                        can_adjust: false,
                        next: Some(launch.scene),
                        switch_bar,
                        owed: launch
                            .owed
                            .iter()
                            .filter(|name| !composed(project, launch.scene, name))
                            .cloned()
                            .collect(),
                    };
                }
            }
            self.launching = None;
        }
        Sections {
            current: self.current_scene,
            start_bar: self.state.section_start,
            held: self.state.held,
            can_adjust: self.launching.is_none(),
            next: self.next_scene,
            switch_bar: self.state.switch_bar(),
            owed: self.owed().to_vec(),
        }
    }
}

/// A jam can start on arbitrary live clips. Name a scene only if exactly one
/// matches all playing tracks.
pub(crate) fn starting_scene(view: &View, tick: f64) -> Option<SceneId> {
    let project = view.project_at(tick);
    let clips: BTreeMap<_, _> = project
        .tracks
        .iter()
        .filter_map(|track| {
            let active = view.active_at(track.id, tick as u64)?;
            Some((track.id, active.clip))
        })
        .collect();
    if clips.is_empty() {
        return None;
    }
    let mut matching = project.scenes.iter().filter(|scene| scene.clips == clips);
    let id = matching.next()?.id;
    matching.next().is_none().then_some(id)
}

/// The players: every name that owns a track, in track order.
pub fn band(project: &Project) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for owner in project.tracks.iter().filter_map(|t| t.owner.as_ref()) {
        if !names.contains(owner) {
            names.push(owner.clone());
        }
    }
    names
}

/// The tracks `player` owns.
pub fn tracks_of(project: &Project, player: &str) -> Vec<TrackId> {
    project
        .tracks
        .iter()
        .filter(|t| t.owner.as_deref() == Some(player))
        .map(|t| t.id)
        .collect()
}

/// What hiring `player` does: it gets `tracks`, which nobody plays yet, and,
/// if given, a style. The Producer's tool and the window share these rules;
/// to give a player's track to someone else, dismiss that player first.
pub fn hire(
    project: &Project,
    player: &str,
    tracks: &[TrackId],
    style: Option<String>,
) -> Result<Vec<Command>, String> {
    let player = player.trim();
    if player.is_empty() {
        return Err("a player needs a name".into());
    }
    if player == PRODUCER || band(project).iter().any(|p| p == player) {
        return Err(format!("the name {player} is taken"));
    }
    if tracks.is_empty() {
        return Err("a player needs at least one track".into());
    }
    for &id in tracks {
        let track = project
            .track(id)
            .ok_or_else(|| format!("there is no {id}"))?;
        if let Some(owner) = &track.owner {
            return Err(format!("{id} belongs to {owner}"));
        }
    }
    let mut cmds: Vec<Command> = tracks
        .iter()
        .map(|&track| Command::SetOwner {
            track,
            owner: Some(player.to_string()),
        })
        .collect();
    cmds.push(Command::SetStyle {
        player: player.to_string(),
        style,
    });
    Ok(cmds)
}

/// Whether `player` has put a clip of its own into `scene`.
pub fn composed(project: &Project, scene: SceneId, player: &str) -> bool {
    project.scene(scene).is_some_and(|scene| {
        tracks_of(project, player)
            .iter()
            .any(|track| scene.clips.contains_key(track))
    })
}

/// The scenes as text: which clip each holds per track.
pub fn scenes(project: &Project) -> String {
    if project.scenes.is_empty() {
        return "No scenes yet.\n".into();
    }
    let mut out = String::new();
    for scene in &project.scenes {
        let cells: Vec<String> = scene
            .clips
            .iter()
            .map(|(track, clip)| format!("{track} plays {clip}"))
            .collect();
        let cells = if cells.is_empty() {
            "empty".to_string()
        } else {
            cells.join(", ")
        };
        out += &format!("scene {} \"{}\": {cells}\n", scene.id.0, scene.name);
    }
    out
}

fn band_text(project: &Project) -> String {
    let names = band(project);
    if names.is_empty() {
        return "The band has no players yet.\n".into();
    }
    names
        .iter()
        .map(|name| {
            let tracks: Vec<String> = tracks_of(project, name)
                .iter()
                .map(|t| t.to_string())
                .collect();
            format!("{name} plays {}\n", tracks.join(" and "))
        })
        .collect()
}

fn how_far(heat: f32) -> &'static str {
    match heat {
        h if h < 0.34 => "Stay close to what plays now: a small variation.",
        h if h < 0.67 => "Develop it: a clear change in one or two parts.",
        _ => "Take it somewhere else: a contrast, a drop, a new idea.",
    }
}

/// The plugins `player` can shape (every one in the project for `None`,
/// the Producer), with their parameters when they run.
pub fn plugins_of(
    project: &Project,
    player: Option<&str>,
    shared: &Shared,
) -> Vec<(String, Option<Arc<Parameters>>)> {
    let mut found = Vec::new();
    let mine = |track: &&Arc<Track>| player.is_none_or(|p| track.owner.as_deref() == Some(p));
    for track in project.tracks.iter().filter(mine) {
        if let Some(instrument) = &track.instrument {
            let live = shared.controls(track.id, &instrument.plugin);
            found.push((instrument.plugin.clone(), live));
        }
        for insert in &track.inserts {
            found.push((insert.plugin.clone(), shared.insert_controls(insert.id)));
        }
    }
    if player.is_none() {
        let buses = project.buses.iter().flat_map(|bus| &bus.inserts);
        for insert in buses.chain(&project.master.inserts) {
            found.push((insert.plugin.clone(), shared.insert_controls(insert.id)));
        }
    }
    found
}

/// What the user (anyone but an agent) changed after revision `since`, as
/// the closing paragraph of an opening; empty when nothing was.
pub fn user_edits(log: &[LogEntry], since: u64) -> String {
    let lines: Vec<String> = log
        .iter()
        .filter(|e| e.rev > since && !matches!(e.author, Author::Agent(_)))
        .map(|e| format!("- {}: {}", e.label, e.lines.join("; ")))
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\nThe user changed this since your last turn. It is deliberate: do not undo it, \
         and do not put back what was removed.\n{}",
        lines.join("\n")
    )
}

/// What the Producer is told when it plans the next section.
pub fn plan_opening(session: &Session, heat: f32, bars: u32) -> String {
    let Session { project, perf } = session;
    format!(
        "The project now:\n{}\n{}\n{}\nThe jam is running and the next section is yours to plan. \
         It will last about {bars} bars. {}\n\
         Make the next scene with add_scene, then call plan_section once with that scene and a \
         brief for every player who should write something new for it. A player without a \
         brief keeps playing its current clip. Hire or dismiss players only if the music needs \
         it. Do not write notes on a player's track yourself.",
        summarize(project, perf, None).trim_end(),
        scenes(project).trim_end(),
        band_text(project).trim_end(),
        how_far(heat),
    )
}

/// What a player is told when it writes its part for the next section.
pub fn compose_opening(
    session: &Session,
    player: &str,
    style: &str,
    scene: SceneId,
    brief: &str,
) -> String {
    let Session { project, perf } = session;
    let mine = tracks_of(project, player);
    let mut out = format!("You are {player}.");
    if !style.is_empty() {
        out += &format!(" {style}");
    }
    out += &format!(
        "\n\nThe project now:\n{}\n",
        summarize(project, perf, mine.first().copied()).trim_end()
    );
    out += &format!("{}\n", scenes(project).trim_end());
    let scene_name = project.scene(scene).map_or("", |s| s.name.as_str());
    out += &format!(
        "\nYour tracks: {}. Write your part for the next section, scene {} \"{scene_name}\": {}\n\
         Write it with write_part (it goes into scene {}).",
        mine.iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        scene.0,
        brief.trim(),
        scene.0,
    );
    out
}

/// What a player is told when it may touch the playing section.
pub fn touch_opening(session: &Session, player: &str, style: &str) -> String {
    let Session { project, perf } = session;
    let mine = tracks_of(project, player);
    let mut out = format!("You are {player}.");
    if !style.is_empty() {
        out += &format!(" {style}");
    }
    out += &format!(
        "\n\nThe project now:\n{}\n\nMake one small change to your clip that is playing now: a \
         fill, a ghost note, a note moved or removed. One or two calls, then stop. It lands on \
         the next bar line.",
        summarize(project, perf, mine.first().copied()).trim_end()
    );
    out
}

/// The switch to the next section: launch its scene on the next bar line
/// and write it into the song for `bars`.
pub fn launch(scene: SceneId, scene_name: &str, bars: u32) -> Transaction {
    Transaction {
        author: Author::Agent(PRODUCER.into()),
        label: format!("{PRODUCER}: next section \"{scene_name}\""),
        at: At::NextBar,
        cmds: vec![
            Command::LaunchScene { scene },
            Command::AppendSection {
                scene,
                bars: bars.min(u32::from(u16::MAX)) as u16,
            },
        ],
    }
}

/// The tracks and style a dismissal was staged against. A name can return to
/// the same tracks after a release and hire, with fresh assignments.
#[derive(Clone, Debug)]
pub struct Dismissal {
    name: String,
    tracks: Vec<(TrackId, Option<Arc<()>>)>,
    style: Option<String>,
}

// A rehire can give the same player the same tracks. Arc<()> compares the
// empty values by default, so compare the retained assignments by identity.
impl PartialEq for Dismissal {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.style == other.style
            && self.tracks.len() == other.tracks.len()
            && self
                .tracks
                .iter()
                .zip(&other.tracks)
                .all(|((id, a), (other_id, b))| {
                    id == other_id && a.as_ref().map(Arc::as_ptr) == b.as_ref().map(Arc::as_ptr)
                })
    }
}

impl Dismissal {
    pub(crate) fn new(project: &Project, player: &str) -> Self {
        Self {
            name: player.to_owned(),
            tracks: project
                .tracks
                .iter()
                .filter(|t| t.owner.as_deref() == Some(player))
                .map(|t| (t.id, Some(t.assignment.clone())))
                .collect(),
            style: project.styles.get(player).cloned(),
        }
    }

    /// Assignments made in this turn get their live identity in its commit.
    pub(super) fn staged_assignments(&mut self, original: &[Arc<Track>], final_project: &Project) {
        for (id, assignment) in &mut self.tracks {
            if let Some(staged) = assignment
                && final_project
                    .track(*id)
                    .is_some_and(|t| Arc::ptr_eq(staged, &t.assignment))
                && !original
                    .iter()
                    .any(|t| t.id == *id && Arc::ptr_eq(staged, &t.assignment))
            {
                *assignment = None;
            }
        }
    }

    pub(super) fn remap(&mut self, ids: &BTreeMap<u64, u64>) {
        for (id, _) in &mut self.tracks {
            if let Some(&new) = ids.get(&u64::from(id.0)) {
                id.0 = new as u32;
            }
        }
    }

    pub(super) fn bind_assignments(&mut self, committed: &[Arc<Track>]) {
        for (id, assignment) in &mut self.tracks {
            if assignment.is_none()
                && let Some(t) = committed
                    .iter()
                    .find(|t| t.id == *id && t.owner.as_deref() == Some(&self.name))
            {
                *assignment = Some(t.assignment.clone());
            }
        }
    }

    pub(crate) fn matches(&self, project: &Project) -> bool {
        project.styles.get(&self.name) == self.style.as_ref()
            && project
                .tracks
                .iter()
                .filter(|t| t.owner.as_deref() == Some(&self.name))
                .count()
                == self.tracks.len()
            && self.tracks.iter().all(|(id, assignment)| {
                project.track(*id).is_some_and(|t| {
                    t.owner.as_deref() == Some(&self.name)
                        && assignment
                            .as_ref()
                            .is_some_and(|owner| Arc::ptr_eq(owner, &t.assignment))
                })
            })
    }

    pub(super) fn transaction(&self) -> Option<Transaction> {
        let mut cmds: Vec<Command> = self
            .tracks
            .iter()
            .map(|(track, _)| Command::SetOwner {
                track: *track,
                owner: None,
            })
            .collect();
        if self.style.is_some() {
            cmds.push(Command::SetStyle {
                player: self.name.clone(),
                style: None,
            });
        }
        (!cmds.is_empty()).then(|| Transaction {
            author: Author::Agent(self.name.clone()),
            label: format!("{} leaves the band", self.name),
            at: At::Now,
            cmds,
        })
    }
}

/// A dismissed player gives its tracks back: only an owner can.
pub fn release(project: &Project, player: &str) -> Option<Transaction> {
    Dismissal::new(project, player).transaction()
}

#[cfg(test)]
#[path = "../tests/jam_status_tests.rs"]
mod status_tests;
