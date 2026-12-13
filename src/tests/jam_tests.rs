// ─── tests/jam_tests.rs ───────────────────────────────────────────────────────
// Players and the jam: what a player may write, the Producer's band tools,
// who may launch and arrange, and one section played end to end by the band
// leader with scripted models.  No network.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded, unbounded};
use serde_json::{Value, json};

use crate::agent::tools::{
    Effect, PluginInfo, Stage, World, player_tools, producer_tools, run_tool,
};
use crate::agent::{self, Activity, Model, Models, PRODUCER, Role, jam};
use crate::command::{Applied, At, Author, Command, Refusal, Session, Transaction, apply_tx};
use crate::conductor::{Handle, spawn};
use crate::engine::registry::Registry;
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Item, Reply, Request, ToolCall};
use crate::llm::mock::{calls, says};
use crate::model::{ClipId, LockTarget, SceneId, TrackId};

const WAIT: Duration = Duration::from_secs(5);

fn cmds(list: Value) -> Vec<Command> {
    serde_json::from_value(list).unwrap()
}

fn run(session: Session, author: Author, list: Value) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds: cmds(list),
    };
    apply_tx(session, &tx, 0)
}

fn agent(name: &str) -> Author {
    Author::Agent(name.into())
}

/// Drums (track 0, clip 1, the Drummer's) and Bass (track 2, clip 3, the
/// Bassist's), both clips playing, and scene 4 "A" holding both.
fn band_session() -> Session {
    let setup = json!([
        { "cmd": "add_track", "name": "Drums", "role": "drums" },
        { "cmd": "add_clip", "track": 0, "launch": true },
        { "cmd": "add_track", "name": "Bass", "role": "bass" },
        { "cmd": "add_clip", "track": 2, "launch": true },
        { "cmd": "add_scene", "name": "A" },
        { "cmd": "set_scene_clip", "scene": 4, "track": 0, "clip": 1 },
        { "cmd": "set_scene_clip", "scene": 4, "track": 2, "clip": 3 },
        { "cmd": "set_owner", "track": 0, "owner": "Drummer" },
        { "cmd": "set_owner", "track": 2, "owner": "Bassist" },
        { "cmd": "play" },
    ]);
    run(Session::default(), Author::User, setup)
        .unwrap()
        .session
}

// ─── what a player may do ─────────────────────────────────────────────────────

fn tool(stage: &mut Stage, name: &str, args: Value) -> (bool, String) {
    let players = jam::band(&stage.session.project);
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &players,
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let call = ToolCall {
        id: "c".into(),
        name: name.into(),
        args,
    };
    let result = run_tool(stage, &world, &call);
    (result.ok, result.content)
}

#[test]
fn a_player_writes_its_own_track_and_nothing_else() {
    let mut stage = Stage::for_player(band_session(), "Drummer");
    let kick = json!({ "start": 0, "len": 240, "pitch": 36 });
    assert!(
        tool(
            &mut stage,
            "write_notes",
            json!({ "clip": 1, "notes": [kick] })
        )
        .0
    );
    let (ok, why) = tool(
        &mut stage,
        "write_notes",
        json!({ "clip": 3, "notes": [kick] }),
    );
    assert!(!ok && why.contains("not yours"), "{why}");
    let (ok, why) = tool(
        &mut stage,
        "set_scene_clip",
        json!({ "scene": 4, "track": 2, "clip": 3 }),
    );
    assert!(!ok && why.contains("not yours"), "{why}");
    // It reads everything, but tempo, tracks and the band are not its business.
    assert!(tool(&mut stage, "get_track", json!({ "track": 2 })).0);
    for (name, args) in [
        ("set_tempo", json!({ "bpm": 90 })),
        ("add_track", json!({ "name": "More" })),
        ("set_owner", json!({ "track": 2, "owner": "Drummer" })),
        ("launch_scene", json!({ "scene": 4 })),
        (
            "hire_player",
            json!({ "name": "Twin", "tracks": [2], "style": "" }),
        ),
    ] {
        let (ok, why) = tool(&mut stage, name, args);
        assert!(!ok && why.contains("not a player's tool"), "{name}: {why}");
    }
    // What it staged is exactly its one write, as itself.
    assert_eq!(stage.cmds.len(), 1);
    assert_eq!(stage.author, agent("Drummer"));
    let offered: Vec<String> = player_tools().into_iter().map(|t| t.name).collect();
    assert!(
        offered.contains(&"add_clip".to_string()) && !offered.contains(&"set_tempo".to_string())
    );
}

#[test]
fn what_a_player_staged_lands_on_the_live_project_as_its_own_work() {
    let live = band_session();
    let mut stage = Stage::for_player(live.clone(), "Bassist");
    let (ok, made) = tool(
        &mut stage,
        "add_clip",
        json!({ "track": 2, "name": "B bass" }),
    );
    assert!(ok, "{made}");
    let clip = serde_json::from_str::<Value>(&made).unwrap()["created"]["clip"].clone();
    assert!(
        tool(
            &mut stage,
            "set_scene_clip",
            json!({ "scene": 4, "track": 2, "clip": clip })
        )
        .0
    );
    let tx = Transaction {
        author: stage.author.clone(),
        label: "Bassist: a part".into(),
        at: At::Now,
        cmds: stage.cmds.clone(),
    };
    let applied = apply_tx(live, &tx, 0).unwrap();
    assert_eq!(applied.created, stage.created);
    // The mask was only on the copy: the Drummer still owns the drums.
    assert_eq!(jam::band(&applied.session.project), ["Drummer", "Bassist"]);
}

#[test]
fn a_turn_prepared_beside_another_is_replayed_with_its_ids_moved() {
    use crate::agent::tools::replay;
    // Both players start from the same project, so both are handed the same
    // new clip id and both put "their" clip into scene 4.
    let base = band_session();
    let part = |player: &str, track: u32| {
        let mut stage = Stage::for_player(base.clone(), player);
        let (_, made) = tool(
            &mut stage,
            "add_clip",
            json!({ "track": track, "name": player }),
        );
        let clip = serde_json::from_str::<Value>(&made).unwrap()["created"]["clip"].clone();
        assert!(
            tool(
                &mut stage,
                "set_scene_clip",
                json!({ "scene": 4, "track": track, "clip": clip })
            )
            .0
        );
        stage
    };
    let (drums, bass) = (part("Drummer", 0), part("Bassist", 2));
    assert_eq!(drums.created, bass.created, "the same id, handed out twice");

    // The Drummer lands first.  The Bassist's turn is staged again on the
    // result: its clip gets the next id, and its scene cell follows it.
    let land = |session: Session, stage: &Stage| {
        let tx = Transaction {
            author: stage.author.clone(),
            label: "part".into(),
            at: At::Now,
            cmds: stage.cmds.clone(),
        };
        apply_tx(session, &tx, 0).unwrap().session
    };
    let after_drums = land(base.clone(), &drums);
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let fresh = Stage::for_player(after_drums.clone(), "Bassist");
    let (replayed, ids) = replay(fresh, &world, &bass.cmds, &bass.created).unwrap();
    assert_ne!(replayed.created, bass.created);
    assert_eq!(ids.len(), 1);
    let both = land(after_drums, &replayed);
    let scene = both.project.scene(SceneId(4)).unwrap();
    let name_of = |track: u32| {
        let clip = scene.clips[&TrackId(track)];
        both.project.clip(clip).unwrap().1.name.clone()
    };
    assert_eq!(
        (name_of(0).as_str(), name_of(2).as_str()),
        ("Drummer", "Bassist")
    );

    // On an unchanged project a replay changes nothing.
    let (same, ids) = replay(
        Stage::for_player(base, "Bassist"),
        &world,
        &bass.cmds,
        &bass.created,
    )
    .unwrap();
    assert_eq!(
        (same.cmds, same.created),
        (bass.cmds.clone(), bass.created.clone())
    );
    assert!(ids.iter().all(|(old, new)| old == new));
}

#[test]
fn a_part_is_a_clip_and_its_cell_in_the_scene_or_neither() {
    let part = |track: u32| {
        json!({ "track": track, "name": "B drums", "bars": 2,
        "notes": [{ "start": 0, "len": 240, "pitch": 36 }] })
    };
    // Outside a compose turn there is no section to write for.
    let mut idle = Stage::for_player(band_session(), "Drummer");
    let (ok, why) = tool(&mut idle, "write_part", part(0));
    assert!(!ok && why.contains("no section"), "{why}");

    let mut stage = Stage {
        scene: Some(SceneId(4)),
        ..Stage::for_player(band_session(), "Drummer")
    };
    let (ok, made) = tool(&mut stage, "write_part", part(0));
    assert!(ok, "{made}");
    let clip = serde_json::from_str::<Value>(&made).unwrap()["created"]["clip"]
        .as_u64()
        .unwrap() as u32;
    let project = &stage.session.project;
    assert_eq!(
        project.scene(SceneId(4)).unwrap().clips[&TrackId(0)],
        ClipId(clip)
    );
    let (_, written) = project.clip(ClipId(clip)).unwrap();
    assert_eq!((written.len, written.notes.len()), (2 * 3840, 1));
    assert_eq!(stage.cmds.len(), 2, "add the clip, fill the cell");

    // Another player's track: refused, and no stray clip is left behind.
    let (ok, why) = tool(&mut stage, "write_part", part(2));
    assert!(!ok && why.contains("not yours"), "{why}");
    // A scene that is gone: the clip it made is taken back.
    let mut lost = Stage {
        scene: Some(SceneId(99)),
        ..Stage::for_player(band_session(), "Drummer")
    };
    let clips_before = lost.session.project.tracks[0].clips.len();
    assert!(!tool(&mut lost, "write_part", part(0)).0);
    assert_eq!(lost.session.project.tracks[0].clips.len(), clips_before);
    assert!(lost.cmds.is_empty() && lost.created.is_empty());
}

// ─── the Producer's band tools ────────────────────────────────────────────────

#[test]
fn hiring_gives_tracks_away_in_the_same_turn_and_dismissing_waits_for_it() {
    let session = run(
        band_session(),
        Author::User,
        json!([{ "cmd": "add_track", "name": "Keys" }]),
    )
    .unwrap()
    .session;
    let keys = session.project.tracks[2].id.0;
    let mut stage = Stage::new(session, agent(PRODUCER));
    let hire = |name: &str, tracks: Value| json!({ "name": name, "tracks": tracks, "style": "Sparse and warm." });
    for (name, tracks, why) in [
        ("Drummer", json!([keys]), "taken"),
        (PRODUCER, json!([keys]), "taken"),
        ("Pianist", json!([]), "at least one track"),
        ("Pianist", json!([0]), "belongs to Drummer"),
        ("Pianist", json!([99]), "no track 99"),
    ] {
        let (ok, reason) = tool(&mut stage, "hire_player", hire(name, tracks));
        assert!(!ok && reason.contains(why), "{name}: {reason}");
    }
    assert!(
        stage.cmds.is_empty() && stage.effects.is_empty(),
        "a refused hire leaves no trace"
    );

    assert!(tool(&mut stage, "hire_player", hire("Pianist", json!([keys]))).0);
    assert_eq!(
        stage.cmds,
        cmds(json!([
            { "cmd": "set_owner", "track": keys, "owner": "Pianist" },
            { "cmd": "set_style", "player": "Pianist", "style": "Sparse and warm." },
        ]))
    );
    assert!(stage.effects.is_empty(), "a player is all in the project");
    // From here on the Producer no longer writes that track.
    let (ok, why) = tool(&mut stage, "add_clip", json!({ "track": keys }));
    assert!(!ok && why.contains("belongs to Pianist"), "{why}");

    assert!(!tool(&mut stage, "dismiss_player", json!({ "name": "Nobody" })).0);
    assert!(tool(&mut stage, "dismiss_player", json!({ "name": "Bassist" })).0);
    assert_eq!(
        stage.cmds.len(),
        2,
        "a dismissal is the player's own to carry out"
    );
    let release = jam::release(&stage.session.project, "Bassist").unwrap();
    assert_eq!(release.author, agent("Bassist"));
    assert_eq!(
        release.cmds,
        cmds(json!([{ "cmd": "set_owner", "track": 2, "owner": null }]))
    );
    assert!(jam::release(&stage.session.project, "Nobody").is_none());
    // A player that leaves takes its style with it.
    let release = jam::release(&stage.session.project, "Pianist").unwrap();
    assert_eq!(
        release.cmds,
        cmds(json!([
            { "cmd": "set_owner", "track": keys, "owner": null },
            { "cmd": "set_style", "player": "Pianist", "style": null },
        ]))
    );
}

#[test]
fn a_hire_needs_a_new_name_and_tracks_nobody_plays() {
    let session = run(
        band_session(),
        Author::User,
        json!([{ "cmd": "add_track", "name": "Keys" }]),
    )
    .unwrap()
    .session;
    let project = &session.project;
    let keys = project.tracks[2].id;
    let style = || Some("Sparse and warm.".to_string());
    for (name, tracks, why) in [
        (" ", vec![keys], "needs a name"),
        ("Drummer", vec![keys], "taken"),
        (PRODUCER, vec![keys], "taken"),
        ("Pianist", vec![], "at least one track"),
        ("Pianist", vec![keys, TrackId(0)], "belongs to Drummer"),
        ("Pianist", vec![TrackId(99)], "no track 99"),
    ] {
        let refused = jam::hire(project, name, &tracks, style()).unwrap_err();
        assert!(refused.contains(why), "{name}: {refused}");
    }
    assert_eq!(
        jam::hire(project, " Pianist ", &[keys], style()).unwrap(),
        cmds(json!([
            { "cmd": "set_owner", "track": keys.0, "owner": "Pianist" },
            { "cmd": "set_style", "player": "Pianist", "style": "Sparse and warm." },
        ]))
    );
}

#[test]
fn a_plan_names_an_existing_scene_and_only_players_of_the_band() {
    let mut stage = Stage::new(band_session(), agent(PRODUCER));
    let plan = |scene: u32, player: &str| json!({ "scene": scene, "briefs": [{ "player": player, "task": "Half time." }] });
    let (ok, why) = tool(&mut stage, "plan_section", plan(77, "Drummer"));
    assert!(!ok && why.contains("add_scene"), "{why}");
    let (ok, why) = tool(&mut stage, "plan_section", plan(4, "Trumpeter"));
    assert!(!ok && why.contains("Drummer, Bassist"), "{why}");
    let (_, made) = tool(&mut stage, "add_scene", json!({ "name": "B" }));
    let scene = serde_json::from_str::<Value>(&made).unwrap()["created"]["scene"]
        .as_u64()
        .unwrap() as u32;
    assert!(tool(&mut stage, "plan_section", plan(scene, "Drummer")).0);
    // Planning again replaces the plan: a section has one.
    assert!(tool(&mut stage, "plan_section", plan(scene, "Bassist")).0);
    assert_eq!(
        stage.effects,
        [Effect::Plan {
            scene: SceneId(scene),
            briefs: vec![("Bassist".into(), "Half time.".into())]
        }]
    );
    let offered: Vec<String> = producer_tools().into_iter().map(|t| t.name).collect();
    for name in [
        "hire_player",
        "dismiss_player",
        "plan_section",
        "set_owner",
        "launch_scene",
    ] {
        assert!(offered.contains(&name.to_string()), "{name}");
    }
}

// ─── who may launch and arrange ───────────────────────────────────────────────

#[test]
fn the_producer_switches_and_arranges_sections_of_tracks_the_players_own() {
    let switch = jam::launch(SceneId(4), "A", 8);
    assert_eq!(switch.author, agent(PRODUCER));
    assert_eq!(switch.at, At::NextBar);
    let applied = apply_tx(band_session(), &switch, 3840).unwrap();
    let project = &applied.session.project;
    for track in &project.tracks {
        assert_eq!(track.timeline.len(), 1, "{}", track.name);
        assert_eq!(
            (track.timeline[0].start, track.timeline[0].len),
            (0, 8 * 3840)
        );
    }
    // But it still cannot write a player's clip or fill a player's cell.
    let producer = agent(PRODUCER);
    let write = json!([{ "cmd": "write_notes", "clip": 1, "notes": [] }]);
    assert!(matches!(
        run(band_session(), producer.clone(), write).unwrap_err(),
        Refusal::NotYours { .. }
    ));
    let cell = json!([{ "cmd": "set_scene_clip", "scene": 4, "track": 0, "clip": null }]);
    assert!(matches!(
        run(band_session(), producer, cell).unwrap_err(),
        Refusal::NotYours { .. }
    ));
}

#[test]
fn a_locked_track_refuses_the_switch_and_nothing_of_it_happens() {
    let lock = json!([{ "cmd": "lock", "target": { "kind": "track", "id": 2 } }]);
    let locked = run(band_session(), Author::User, lock).unwrap().session;
    let refusal = apply_tx(locked.clone(), &jam::launch(SceneId(4), "A", 8), 3840).unwrap_err();
    assert_eq!(refusal, Refusal::Locked(LockTarget::Track(TrackId(2))));
    // The drums, which come first in the scene, were not placed either.
    assert!(locked.project.tracks.iter().all(|t| t.timeline.is_empty()));
    let clip_lock = json!([{ "cmd": "lock", "target": { "kind": "clip", "id": 3 } }]);
    let locked = run(band_session(), Author::User, clip_lock)
        .unwrap()
        .session;
    let refusal = apply_tx(locked, &jam::launch(SceneId(4), "A", 8), 3840).unwrap_err();
    assert_eq!(refusal, Refusal::Locked(LockTarget::Clip(ClipId(3))));
}

#[test]
fn a_player_cannot_launch_or_arrange_another_players_track() {
    for cmd in [
        json!([{ "cmd": "launch_scene", "scene": 4 }]),
        json!([{ "cmd": "append_section", "scene": 4, "bars": 8 }]),
        json!([{ "cmd": "place_clip", "clip": 3, "start": 0, "len": 3840 }]),
    ] {
        let refusal = run(band_session(), agent("Drummer"), cmd.clone()).unwrap_err();
        assert!(
            matches!(&refusal, Refusal::NotYours { owner, .. } if owner == "Bassist"),
            "{cmd}: {refusal}"
        );
    }
    // Its own clip it may place.
    let own = json!([{ "cmd": "place_clip", "clip": 1, "start": 0, "len": 3840 }]);
    assert!(run(band_session(), agent("Drummer"), own).is_ok());
}

// ─── the band and what it is told ─────────────────────────────────────────────

#[test]
fn the_band_is_whoever_owns_tracks_and_a_part_counts_when_it_is_in_the_scene() {
    let session = band_session();
    let project = &session.project;
    assert_eq!(jam::band(project), ["Drummer", "Bassist"]);
    assert_eq!(jam::tracks_of(project, "Bassist"), [TrackId(2)]);
    assert!(jam::composed(project, SceneId(4), "Drummer"));
    assert!(!jam::composed(project, SceneId(4), "Nobody"));
    assert!(!jam::composed(project, SceneId(99), "Drummer"));
    assert!(jam::band(&Session::default().project).is_empty());
}

#[test]
fn each_kind_of_turn_is_told_what_it_needs() {
    let session = band_session();
    let plan = jam::plan_opening(&session, 0.9, 12);
    for needle in [
        "scene 4 \"A\"",
        "Drummer plays track 0",
        "about 12 bars",
        "plan_section",
        "contrast",
    ] {
        assert!(plan.contains(needle), "plan lacks {needle:?}:\n{plan}");
    }
    assert!(jam::plan_opening(&session, 0.1, 32).contains("small variation"));
    let compose = jam::compose_opening(
        &session,
        "Bassist",
        "Deep and patient.",
        SceneId(4),
        "Hold the root.",
    );
    for needle in [
        "You are Bassist. Deep and patient.",
        "Your tracks: track 2",
        "scene 4 \"A\": Hold the root.",
        "write_part (it goes into scene 4)",
    ] {
        assert!(
            compose.contains(needle),
            "compose lacks {needle:?}:\n{compose}"
        );
    }
    let touch = jam::touch_opening(&session, "Drummer", "");
    assert!(
        touch.starts_with("You are Drummer.\n") && touch.contains("one small change"),
        "{touch}"
    );
}

// ─── one section, played by the band leader ───────────────────────────────────

/// Stands in for the Producer planning: it makes a scene, reads the new id
/// from the tool result and plans with a brief for both players.
struct Planner;

fn last_result(request: &Request<'_>) -> Option<Value> {
    match request.items.last() {
        Some(Item::Results(results)) => serde_json::from_str(&results[0].content).ok(),
        _ => None,
    }
}

impl ChatBackend for Planner {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        Ok(match (request.items.len(), last_result(request)) {
            (1, _) => calls(&[("add_scene", json!({ "name": "B" }))]),
            (3, Some(made)) => calls(&[(
                "plan_section",
                json!({ "scene": made["created"]["scene"], "briefs": [
                    { "player": "Drummer", "task": "Half time." },
                    { "player": "Bassist", "task": "Octaves." },
                ]}),
            )]),
            _ => says("Next: B, half time."),
        })
    }
}

/// Stands in for a player: it writes its part for the section in one call.
struct Player {
    track: u32,
}

impl ChatBackend for Player {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        let Some(Item::User(opening)) = request.items.first() else {
            panic!("no opening")
        };
        // Only a compose turn is asked for a part; a touch just passes.
        let composing = opening.contains("Write it with write_part");
        let note = json!({ "start": 0, "len": 480, "pitch": 40 });
        Ok(match (composing, request.items.len()) {
            (true, 1) => calls(&[(
                "write_part",
                json!({ "track": self.track, "name": "B part", "bars": 1, "notes": [note] }),
            )]),
            (true, _) => says("Done."),
            (false, _) => says("Left it as it is."),
        })
    }
}

/// Pause at the start of each turn and after a player has staged a part.
struct PausedRound {
    agent: String,
    entered: Sender<(String, Sender<()>)>,
    backend: Box<dyn ChatBackend + Send>,
}

impl ChatBackend for PausedRound {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        if request.items.len() == 1 || (self.agent != PRODUCER && request.items.len() == 3) {
            let (resume, wait) = bounded(1);
            if self.entered.send((self.agent.clone(), resume)).is_ok() {
                let _ = wait.recv_timeout(WAIT);
            }
        }
        self.backend.round(request)
    }
}

fn scripted(entered: Sender<(String, Sender<()>)>) -> Models {
    Arc::new(move |role, name| {
        let backend: Box<dyn ChatBackend + Send> = match (role, name) {
            (Role::Producer, _) => Box::new(Planner),
            (Role::Player, "Drummer") => Box::new(Player { track: 0 }),
            (Role::Player, _) => Box::new(Player { track: 2 }),
        };
        Model {
            backend: Box::new(PausedRound {
                agent: name.into(),
                entered: entered.clone(),
                backend,
            }),
            name: "scripted".into(),
            note: None,
            mock: false,
        }
    })
}

fn until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < WAIT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn conductor_with_band() -> Handle {
    let handle = spawn(Session::default(), Box::new(|_| true)).0;
    let setup = Transaction {
        author: Author::User,
        label: "band".into(),
        at: At::Now,
        cmds: band_session_commands(),
    };
    handle.submit(setup).recv_timeout(WAIT).unwrap().unwrap();
    handle
}

fn band_session_commands() -> Vec<Command> {
    cmds(json!([
        { "cmd": "add_track", "name": "Drums", "role": "drums" },
        { "cmd": "add_clip", "track": 0, "launch": true },
        { "cmd": "add_track", "name": "Bass", "role": "bass" },
        { "cmd": "add_clip", "track": 2, "launch": true },
        { "cmd": "add_scene", "name": "A" },
        { "cmd": "set_scene_clip", "scene": 4, "track": 0, "clip": 1 },
        { "cmd": "set_scene_clip", "scene": 4, "track": 2, "clip": 3 },
        { "cmd": "set_owner", "track": 0, "owner": "Drummer" },
        { "cmd": "set_owner", "track": 2, "owner": "Bassist" },
        { "cmd": "play" },
    ]))
}

#[test]
fn the_initial_section_names_only_an_unambiguous_scene() {
    let conductor = conductor_with_band();
    assert_eq!(
        jam::starting_scene(&conductor.view(), 0.0),
        Some(SceneId(4))
    );
    conductor
        .submit(Transaction {
            author: Author::User,
            label: "Duplicate scene".into(),
            at: At::Now,
            cmds: cmds(json!([
                { "cmd": "add_scene", "name": "Duplicate" },
                { "cmd": "set_scene_clip", "scene": 5, "track": 0, "clip": 1 },
                { "cmd": "set_scene_clip", "scene": 5, "track": 2, "clip": 3 }
            ])),
        })
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(jam::starting_scene(&conductor.view(), 0.0), None);
}

#[test]
fn a_jam_plans_composes_in_parallel_and_switches_on_the_bar() {
    let conductor = conductor_with_band();
    // The tests play the clock: bar 0 of a section, at 120 BPM in 4/4.
    conductor.shared().clock.set(true, 10.0);
    let (entered, turns) = unbounded();
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        scripted(entered),
        agent::Outside::new(None, "/nonexistent".into()),
    );
    agents.set_heat(1.0);
    agents.jam(true);

    let entered = |expected| {
        let (agent, resume): (String, Sender<()>) = turns.recv_timeout(WAIT).unwrap();
        assert_eq!(agents.status(|s| s.activity(&agent)), expected);
        (agent, resume)
    };
    let (planner, resume) = entered(Activity::Planning);
    assert_eq!(planner, PRODUCER);
    resume.send(()).unwrap();
    let (first, resume_first) = entered(Activity::Composing);
    let (second, resume_second) = entered(Activity::Composing);
    assert_ne!(first, second);
    let sections = || agents.status(|s| s.sections.clone().unwrap());
    until("the two outstanding parts", || sections().owed.len() == 2);
    assert_eq!(sections().current, Some(SceneId(4)));
    resume_first.send(()).unwrap();
    let (writer, finish) = entered(Activity::Composing);
    assert_eq!(writer, first);
    let view = conductor.view();
    let project = &view.session.project;
    let draft = |project| agents.status(|s| s.draft(&writer, &view, project));
    let parts = draft(project);
    let [(track, clip)] = parts.as_slice() else {
        panic!("one staged part for {writer}")
    };
    assert_eq!(clip.name, "B part");
    assert_eq!(clip.notes.len(), 1);
    let scene = sections().next.unwrap();
    assert!(project.scene(scene).unwrap().clips.is_empty());
    assert!(project.clip(clip.id).is_none());
    let mut replaced = project.clone();
    replaced.scene_mut(scene).unwrap().allocation = Arc::default();
    assert!(draft(&replaced).is_empty());
    let mut rehired = project.clone();
    let owner = rehired.tracks.iter_mut().find(|t| t.id == *track).unwrap();
    Arc::make_mut(owner).assignment = Arc::default();
    assert!(draft(&rehired).is_empty());
    finish.send(()).unwrap();
    let (touching, resume_touch) = entered(Activity::Touching);
    assert_eq!(touching, first);
    assert!(draft(project).is_empty());
    until("one outstanding part", || {
        sections().owed == [second.as_str()]
    });
    resume_touch.send(()).unwrap();
    resume_second.send(()).unwrap();
    // Subsequent turns run freely.
    drop(turns);

    // The Producer plans scene B and both players write their part for it.
    let scene_b = || {
        let view = conductor.view();
        view.session
            .project
            .scenes
            .iter()
            .find(|s| s.name == "B")
            .map(|s| (s.id, s.clips.len()))
    };
    until("both parts in scene B", || {
        scene_b().is_some_and(|(_, cells)| cells == 2)
    });
    until("the next section to be ready", || {
        agents.status(|s| s.section.contains("ready"))
    });
    let (scene, _) = scene_b().unwrap();
    assert_eq!(sections().next, Some(scene));
    assert!(sections().owed.is_empty());
    assert_eq!(agents.status(|s| s.players.clone()), ["Drummer", "Bassist"]);
    // Nothing that sounds has changed yet.
    let playing = |track: u32| {
        conductor
            .view()
            .session
            .perf
            .active
            .get(&TrackId(track))
            .map(|a| a.clip)
    };
    assert_eq!((playing(0), playing(2)), (Some(ClipId(1)), Some(ClipId(3))));

    // Heat 1 at 120 BPM: 16-bar sections.  On the last bar the switch is
    // sent for the bar line, and the conductor lands it there.
    let bar = 3840.0;
    conductor.shared().clock.set(true, 16.0 * bar - 192.0);
    until("the switch to scene B", || {
        let view = conductor.view();
        let cells = &view.session.project.scene(scene).unwrap().clips;
        playing(0) == cells.get(&TrackId(0)).copied()
            && playing(2) == cells.get(&TrackId(2)).copied()
    });
    let view = conductor.view();
    // The conductor prepares the switch just before it can be heard.
    assert_eq!(sections().current, Some(SceneId(4)));
    assert_eq!(sections().next, Some(scene));
    conductor.shared().clock.set(true, 16.0 * bar);
    until("B to become the current section", || {
        sections().current == Some(scene)
    });
    let project = &view.session.project;
    assert!(
        project.tracks.iter().all(|t| t.timeline.len() == 1),
        "the section is in the song"
    );
    assert!(
        view.log.iter().any(|entry| entry.author == agent(PRODUCER)
            && entry.label == "Producer: next section \"B\"")
    );
    // Each part was its player's own transaction.
    for player in ["Drummer", "Bassist"] {
        assert!(
            view.log.iter().any(|e| e.author == agent(player)),
            "{player} wrote nothing"
        );
    }
    agents.jam(false);
    until("the jam to stop", || {
        agents.status(|s| !s.jam && s.sections.is_none())
    });
}

#[test]
fn the_producer_answers_listens_and_returns_to_idle() {
    struct Listener(Sender<Sender<()>>);
    impl ChatBackend for Listener {
        fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
            let (resume, wait) = bounded(1);
            self.0.send(resume).unwrap();
            wait.recv_timeout(WAIT).unwrap();
            Ok(if request.items.len() == 1 {
                calls(&[("listen", json!({ "seconds": 1 }))])
            } else {
                says("Heard.")
            })
        }
    }
    let (round, rounds) = unbounded();
    let models: Models = Arc::new(move |_, _| Model {
        backend: Box::new(Listener(round.clone())),
        name: "scripted".into(),
        note: None,
        mock: false,
    });
    let (heard, listening) = bounded(1);
    let (resume, wait) = bounded(1);
    let outside = agent::Outside {
        ears: Arc::new(move |_, _| {
            heard.send(()).unwrap();
            wait.recv_timeout(WAIT).unwrap();
            Err("no samples".into())
        }),
        ..agent::Outside::new(None, "/nonexistent".into())
    };
    let agents = agent::spawn_with(conductor_with_band(), Registry::default(), models, outside);
    let activity = || agents.status(|s| s.activity(PRODUCER));
    agents.prompt("Listen to the master.");
    let first = rounds.recv_timeout(WAIT).unwrap();
    assert_eq!(activity(), Activity::Answering);
    first.send(()).unwrap();
    listening.recv_timeout(WAIT).unwrap();
    assert_eq!(activity(), Activity::Listening);
    resume.send(()).unwrap();
    let second = rounds.recv_timeout(WAIT).unwrap();
    assert_eq!(activity(), Activity::Answering);
    second.send(()).unwrap();
    until("the Producer to finish", || activity() == Activity::Idle);
}

#[test]
fn the_jam_does_not_start_on_the_mock() {
    let conductor = conductor_with_band();
    let agents = agent::spawn_with(
        conductor,
        Registry::default(),
        agent::models(true),
        agent::Outside::new(None, "/nonexistent".into()),
    );
    agents.jam(true);
    until("the refusal", || {
        agents.status(|s| s.lines.iter().any(|l| l.text.contains("real model")))
    });
    assert!(!agents.status(|s| s.jam));
}

#[test]
fn hiring_through_a_prompt_puts_the_player_in_the_band() {
    let conductor = spawn(Session::default(), Box::new(|_| true)).0;
    let setup = Transaction {
        author: Author::User,
        label: "keys".into(),
        at: At::Now,
        cmds: cmds(json!([{ "cmd": "add_track", "name": "Keys" }])),
    };
    conductor.submit(setup).recv_timeout(WAIT).unwrap().unwrap();
    struct Hires;
    impl ChatBackend for Hires {
        fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
            Ok(match request.items.len() {
                1 => calls(&[(
                    "hire_player",
                    json!({ "name": "Pianist", "tracks": [0], "style": "Sparse." }),
                )]),
                _ => says("Hired a pianist for the keys."),
            })
        }
    }
    let models: Models = Arc::new(|_, _| Model {
        backend: Box::new(Hires),
        name: "scripted".into(),
        note: None,
        mock: false,
    });
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        models,
        agent::Outside::new(None, "/nonexistent".into()),
    );
    agents.prompt("get me a pianist for the keys");
    until("the pianist", || {
        agents.status(|s| s.players == ["Pianist"])
    });
    let view = conductor.view();
    assert_eq!(
        view.session.project.tracks[0].owner.as_deref(),
        Some("Pianist")
    );
    assert_eq!(
        view.undo.as_deref(),
        Some("Producer: get me a pianist for the keys")
    );
}

/// Two real sections in a row, with the clock running in real time.  For
/// each, the Producer plans it and two players write their parts at the
/// same time; the switch lands on the bar line and the section goes into the
/// song.  Billed: a few cents (held under 10).  Needs OPENAI_API_KEY.
#[test]
#[ignore = "bills two real jam sections (OPENAI_API_KEY from env or .env)"]
fn live_jam_plays_two_sections_planned_and_written_by_the_band() {
    use crate::llm::backend::session_spent_usd;
    let conductor = conductor_with_band();
    let started = Instant::now();
    // No engine runs here, so the test is the clock: 120 BPM, 1920 ticks a second.
    let clock = conductor.shared().clone();
    std::thread::spawn(move || {
        loop {
            clock
                .clock
                .set(true, started.elapsed().as_secs_f64() * 1920.0);
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let before = session_spent_usd();
    let agents = agent::spawn_with(
        conductor.clone(),
        Registry::default(),
        agent::models(false),
        agent::Outside::new(None, "/nonexistent".into()),
    );
    agents.set_heat(0.7);
    agents.jam(true);
    let in_song = || {
        let view = conductor.view();
        let tracks = &view.session.project.tracks;
        tracks.iter().map(|t| t.timeline.len()).max().unwrap_or(0)
    };
    for section in 1..=2 {
        while in_song() < section {
            assert!(
                started.elapsed() < Duration::from_secs(300),
                "section {section} did not start: {:#?}",
                agents.status(|s| (s.section.clone(), s.lines.clone()))
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        let bar = conductor.clock().1 / 3840.0;
        println!("section {section} began on bar {bar:.2}");
    }
    agents.jam(false);
    for line in agents.status(|s| s.lines.clone()) {
        println!("{:?}: {}", line.who, line.text);
    }
    let spent = session_spent_usd() - before;
    println!(
        "two sections took {:.0} s and ${spent:.4}",
        started.elapsed().as_secs_f64()
    );
    let view = conductor.view();
    let project = &view.session.project;
    println!("{}", jam::scenes(project));
    assert!(
        project.scenes.len() >= 3,
        "the opening scene and two new ones"
    );
    for scene in &project.scenes[1..3] {
        assert!(!scene.clips.is_empty(), "nobody wrote for {}", scene.name);
        for clip in scene.clips.values() {
            let notes = &project.clip(*clip).unwrap().1.notes;
            assert!(!notes.is_empty(), "an empty part in {}", scene.name);
        }
    }
    // What plays is the second new section's scene.
    for (track, clip) in &project.scenes[2].clips {
        assert_eq!(
            view.session.perf.active.get(track).map(|a| a.clip),
            Some(*clip)
        );
    }
    assert!(spent < 0.10, "two sections cost ${spent:.4}");
}
