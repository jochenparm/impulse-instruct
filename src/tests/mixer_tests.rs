// ─── tests/mixer_tests.rs ────────────────────────────────────────────────────
// The mixer's commands: inserts, buses, sends, the master and automation.

use crate::command::{
    Applied, At, Author, Command, Created, Refusal, Session, Transaction, apply_tx,
};
use crate::model::{
    AutoPoint, Automation, BusId, ClipId, InsertId, LockTarget, ParamTarget, StripRef, TrackId,
};

const TRACK: TrackId = TrackId(0);
const CLIP: ClipId = ClipId(1);

fn run(session: Session, author: Author, cmds: Vec<Command>) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds,
    };
    apply_tx(session, &tx, 0)
}

fn user(session: Session, cmds: Vec<Command>) -> Applied {
    run(session, Author::User, cmds).expect("the commands apply")
}

/// Track 0 with its two-bar clip 1.
fn session() -> Session {
    let cmds = vec![
        Command::AddTrack {
            name: "Keys".into(),
            role: None,
        },
        Command::AddClip {
            track: TRACK,
            name: None,
            bars: Some(2),
            notes: None,
            launch: None,
        },
    ];
    user(Session::default(), cmds).session
}

fn add_insert(strip: StripRef, plugin: &str, at: Option<u32>) -> Command {
    Command::AddInsert {
        strip,
        plugin: plugin.into(),
        at,
    }
}

fn midi(plugin: &str, at: Option<u32>) -> Command {
    Command::AddMidiEffect {
        track: TRACK,
        plugin: plugin.into(),
        at,
    }
}

fn plugins(session: &Session, strip: StripRef) -> Vec<String> {
    let inserts = session.project.inserts(strip).unwrap();
    inserts.iter().map(|i| i.plugin.clone()).collect()
}

fn key(insert: InsertId, source: StripRef, enabled: bool) -> Command {
    Command::SetSidechain {
        insert,
        sidechain: Some(crate::model::Sidechain { source, enabled }),
    }
}

#[test]
fn sidechains_follow_their_insert_and_cannot_close_a_send_loop() {
    use crate::projects::{file::Content, folder};
    let strip = StripRef::Track { track: TRACK };
    let bus = BusId(2);
    let source = StripRef::Bus { bus };
    let s = user(
        session(),
        vec![
            Command::AddBus {
                name: "Room".into(),
            },
            midi("arp", None),
            add_insert(strip, "gate", None),
        ],
    )
    .session;
    let insert = s.project.inserts(strip).unwrap()[1].id;
    let midi = s.project.inserts(strip).unwrap()[0].id;
    for (id, from) in [
        (midi, source),
        (insert, strip),
        (insert, StripRef::Master),
        (insert, StripRef::Track { track: TrackId(99) }),
    ] {
        assert!(!s.project.can_key(id, from));
        assert!(run(s.clone(), Author::Api, vec![key(id, from, true)]).is_err());
    }
    assert!(s.project.can_key(insert, source));
    let s = user(
        s,
        vec![
            key(insert, source, true),
            Command::BypassInsert {
                insert,
                bypass: true,
            },
        ],
    )
    .session;
    let send = Command::SetSend {
        track: TRACK,
        bus,
        level: Some(0.),
    };
    assert!(run(s.clone(), Author::Api, vec![send.clone()]).is_err());
    let s = user(s, vec![key(insert, source, false), send]).session;
    assert!(!s.project.can_key(insert, source));
    assert!(run(s.clone(), Author::Api, vec![key(insert, source, true)]).is_err());
    let content = Content::of(&s.project, &s.perf, vec![]);
    let restored = folder::read(&folder::files(&content).unwrap()).unwrap();
    assert_eq!(restored, content);
    let mut invalid = s.project.clone();
    invalid
        .insert_mut(insert)
        .unwrap()
        .sidechain
        .as_mut()
        .unwrap()
        .enabled = true;
    assert!(
        crate::command::check::check(&invalid)
            .unwrap_err()
            .contains("feedback")
    );
    let s = user(s, vec![Command::RemoveBus { bus }]).session;
    assert!(s.project.insert(insert).unwrap().2.sidechain.is_none());
}

#[test]
fn sidechain_choices_match_routing_through_nested_groups_and_returns() {
    let outer = TrackId(3);
    let bus = BusId(4);
    let s = user(
        session(),
        vec![
            Command::GroupTracks {
                tracks: vec![TRACK],
                name: "Keys".into(),
            },
            Command::GroupTracks {
                tracks: vec![TrackId(2)],
                name: "Band".into(),
            },
            Command::AddBus {
                name: "Hall".into(),
            },
            Command::SetSend {
                track: outer,
                bus,
                level: Some(0.),
            },
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
        ],
    )
    .session;
    let strips: Vec<_> = s.project.strips().map(|(strip, _)| strip).collect();
    let inserts = strips
        .iter()
        .map(|&strip| add_insert(strip, "gate", None))
        .collect();
    let s = user(s, inserts).session;
    let bass = StripRef::Track { track: TrackId(5) };
    let gate = s.project.inserts(bass).unwrap()[0].id;
    for enabled in [false, true] {
        let s = user(s.clone(), vec![key(gate, StripRef::Bus { bus }, enabled)]).session;
        for (target, inserts) in s.project.strips() {
            let insert = inserts[0].id;
            let choices = s.project.key_sources(insert);
            for &source in &strips {
                let allowed = run(s.clone(), Author::Api, vec![key(insert, source, true)]).is_ok();
                assert_eq!(
                    choices.contains(&source),
                    allowed,
                    "{source:?} -> {target:?}, return enabled: {enabled}"
                );
            }
        }
    }
}

#[test]
fn grouping_and_source_removal_respect_the_full_key_path() {
    let track = StripRef::Track { track: TRACK };
    let other = TrackId(2);
    let group = TrackId(3);
    let source = StripRef::Track { track: group };
    let s = user(
        session(),
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::GroupTracks {
                tracks: vec![other],
                name: "Rhythm".into(),
            },
            add_insert(track, "compressor", None),
            add_insert(source, "expander", None),
        ],
    )
    .session;
    let insert = s.project.inserts(track).unwrap()[0].id;
    let expander = s.project.inserts(source).unwrap()[0].id;
    let s = user(s, vec![key(insert, source, true)]).session;
    assert!(!s.project.can_key(expander, track));
    assert!(
        run(
            s.clone(),
            Author::Api,
            vec![Command::SetTrackGroup {
                track: TRACK,
                group: Some(group)
            }]
        )
        .is_err()
    );
    let mut invalid = s.project.clone();
    invalid.tracks.retain(|t| t.id == TRACK);
    assert!(
        crate::command::check::check(&invalid)
            .unwrap_err()
            .contains("missing")
    );
    let s = user(
        s,
        vec![Command::Lock {
            target: LockTarget::Track(TRACK),
        }],
    )
    .session;
    let remove = Command::RemoveTrack { track: group };
    assert_eq!(
        run(
            s.clone(),
            Author::Agent("Producer".into()),
            vec![remove.clone()]
        )
        .unwrap_err(),
        Refusal::Locked(LockTarget::Track(TRACK))
    );
    let s = user(s, vec![remove]).session;
    assert!(s.project.insert(insert).unwrap().2.sidechain.is_none());
}

#[test]
fn inserts_go_where_asked_and_a_chain_holds_seven() {
    let track = StripRef::Track { track: TRACK };
    let done = user(
        session(),
        vec![
            add_insert(track, "eq", None),
            add_insert(track, "comp", Some(0)),
            add_insert(track, "delay", Some(9)),
        ],
    );
    assert_eq!(
        done.created,
        [
            Created::Insert(InsertId(2)),
            Created::Insert(InsertId(3)),
            Created::Insert(InsertId(4))
        ]
    );
    assert_eq!(plugins(&done.session, track), ["comp", "eq", "delay"]);
    let full = user(
        done.session,
        (0..4).map(|_| add_insert(track, "more", None)).collect(),
    );
    let refused = run(
        full.session,
        Author::User,
        vec![add_insert(track, "eighth", None)],
    );
    assert!(
        matches!(&refused, Err(Refusal::Invalid(m)) if m.contains("at most 7")),
        "{refused:?}"
    );
}

#[test]
fn midi_effects_stay_before_audio_effects_and_share_the_strip_budget() {
    let track = StripRef::Track { track: TRACK };
    let from_json: Command =
        serde_json::from_str(r#"{"cmd":"add_midi_effect","track":0,"plugin":"arp"}"#).unwrap();
    let mut s = user(
        session(),
        vec![
            add_insert(track, "eq", None),
            from_json,
            midi("chord", Some(0)),
            add_insert(track, "amp", Some(0)),
        ],
    )
    .session;
    assert_eq!(plugins(&s, track), ["chord", "arp", "amp", "eq"]);
    s = user(
        s,
        vec![
            Command::MoveInsert {
                insert: InsertId(4),
                to: 99,
            },
            Command::MoveInsert {
                insert: InsertId(2),
                to: 0,
            },
            Command::BypassInsert {
                insert: InsertId(3),
                bypass: true,
            },
        ],
    )
    .session;
    assert_eq!(plugins(&s, track), ["arp", "chord", "eq", "amp"]);
    let chain = s.project.inserts(track).unwrap();
    assert!(chain[0].bypass && chain[0].midi_effect && chain[1].midi_effect);
    assert!(!chain[2].midi_effect && !chain[3].midi_effect);
    let saved = serde_json::to_value(chain).unwrap();
    assert_eq!(saved[1]["midi_effect"], true);
    assert!(saved[2].get("midi_effect").is_none());
    let reopened: Vec<crate::model::Insert> = serde_json::from_value(saved).unwrap();
    assert_eq!(reopened, chain);
    let full = user(s, (0..3).map(|_| midi("more", None)).collect());
    let refused = run(full.session, Author::User, vec![midi("eighth", None)]);
    assert!(matches!(refused, Err(Refusal::Invalid(m)) if m.contains("at most 7")));
}

#[test]
fn a_saved_chain_cannot_run_midi_after_audio_or_on_an_audio_bus() {
    let mut p = user(
        session(),
        vec![
            midi("chord", None),
            add_insert(StripRef::Track { track: TRACK }, "amp", None),
            Command::AddBus {
                name: "echo".into(),
            },
        ],
    )
    .session
    .project;
    let check = crate::command::check::check;
    check(&p).unwrap();
    std::sync::Arc::make_mut(&mut p.tracks[0])
        .inserts
        .swap(0, 1);
    assert!(check(&p).unwrap_err().contains("precede"));
    let effect = std::sync::Arc::make_mut(&mut p.tracks[0])
        .inserts
        .pop()
        .unwrap();
    p.master.inserts.push(effect);
    assert!(check(&p).unwrap_err().contains("only a track"));
    std::sync::Arc::make_mut(&mut p.buses[0]).inserts = std::mem::take(&mut p.master.inserts);
    assert!(check(&p).unwrap_err().contains("only a track"));
}

#[test]
fn inserts_move_change_and_go() {
    let master = StripRef::Master;
    let s = user(
        session(),
        vec![add_insert(master, "a", None), add_insert(master, "b", None)],
    )
    .session;
    let (a, b) = (InsertId(2), InsertId(3));
    let s = user(
        s,
        vec![
            Command::MoveInsert { insert: b, to: 0 },
            Command::BypassInsert {
                insert: a,
                bypass: true,
            },
            Command::SetInsertParam {
                insert: a,
                id: 7,
                value: 0.25,
            },
        ],
    )
    .session;
    assert_eq!(plugins(&s, master), ["b", "a"]);
    let (_, _, insert) = s.project.insert(a).unwrap();
    assert!(insert.bypass);
    assert_eq!(insert.params.get(&7), Some(&0.25));
    let bad = Command::SetInsertParam {
        insert: a,
        id: 7,
        value: f64::NAN,
    };
    assert!(run(s.clone(), Author::User, vec![bad]).is_err());
    let s = user(s, vec![Command::RemoveInsert { insert: b }]).session;
    assert_eq!(plugins(&s, master), ["a"]);
    let gone = run(s, Author::User, vec![Command::RemoveInsert { insert: b }]);
    assert!(matches!(&gone, Err(Refusal::Invalid(m)) if m.contains("insert 3")));
}

#[test]
fn a_locked_track_refuses_its_inserts_but_the_master_is_everyones() {
    let s = user(
        session(),
        vec![Command::Lock {
            target: LockTarget::Track(TRACK),
        }],
    )
    .session;
    let agent = || Author::Agent("Producer".into());
    assert_eq!(
        run(s.clone(), agent(), vec![midi("arp", None)]).unwrap_err(),
        Refusal::Locked(LockTarget::Track(TRACK))
    );
    let on_track = add_insert(StripRef::Track { track: TRACK }, "eq", None);
    assert_eq!(
        run(s.clone(), agent(), vec![on_track]).unwrap_err(),
        Refusal::Locked(LockTarget::Track(TRACK))
    );
    let on_master = add_insert(StripRef::Master, "limiter", None);
    assert!(run(s, agent(), vec![on_master]).is_ok());
}

#[test]
fn sends_need_their_bus_and_go_with_it() {
    let done = user(
        session(),
        vec![Command::AddBus {
            name: "Reverb".into(),
        }],
    );
    let bus = BusId(2);
    assert_eq!(done.created, [Created::Bus(bus)]);
    let send = |level| Command::SetSend {
        track: TRACK,
        bus,
        level,
    };
    let s = user(done.session, vec![send(Some(0.5)), send(Some(0.25))]).session;
    let sends = &s.project.track(TRACK).unwrap().sends;
    assert_eq!(
        sends.len(),
        1,
        "a second send to one bus replaces the first"
    );
    assert_eq!(sends[0].level, 0.25);
    assert!(run(s.clone(), Author::User, vec![send(Some(3.0))]).is_err());
    let elsewhere = Command::SetSend {
        track: TRACK,
        bus: BusId(99),
        level: Some(1.0),
    };
    assert!(run(s.clone(), Author::User, vec![elsewhere]).is_err());
    let loud = Command::SetBusMix {
        bus,
        gain: Some(2.5),
        pan: None,
        mute: None,
    };
    assert!(run(s.clone(), Author::User, vec![loud]).is_err());

    let s = user(s, vec![Command::RemoveBus { bus }]).session;
    assert!(s.project.buses.is_empty());
    assert!(s.project.track(TRACK).unwrap().sends.is_empty());
}

#[test]
fn send_taps_belong_to_connections_and_survive_level_edits_and_reopening() {
    use crate::model::{Send, SendTap};
    use crate::projects::{file::Content, folder};
    let bus = BusId(2);
    let old: Send = serde_json::from_str(r#"{"bus":2,"level":0.4}"#).unwrap();
    assert_eq!(old.tap, SendTap::Post);
    let route = |level| Command::SetSend {
        track: TRACK,
        bus,
        level,
    };
    let pre = Command::SetSendTap {
        track: TRACK,
        bus,
        tap: SendTap::Pre,
    };
    let s = user(
        session(),
        vec![Command::AddBus {
            name: "Plate".into(),
        }],
    )
    .session;
    assert!(run(s.clone(), Author::Api, vec![pre.clone()]).is_err());
    let s = user(s, vec![route(Some(1.)), pre.clone(), route(Some(0.))]).session;
    let send = s.project.send(TRACK, bus).unwrap();
    assert_eq!((send.level, send.tap), (0., SendTap::Pre));
    let owner = send.allocation.clone();
    let s = user(
        s,
        vec![Command::SetSendLevel {
            track: TRACK,
            bus,
            level: 0.6,
        }],
    )
    .session;
    let send = s.project.send(TRACK, bus).unwrap();
    assert_eq!((send.level, send.tap), (0.6, SendTap::Pre));
    assert!(std::sync::Arc::ptr_eq(&owner, &send.allocation));
    let content = Content::of(&s.project, &s.perf, vec![]);
    let restored = folder::read(&folder::files(&content).unwrap()).unwrap();
    assert_eq!(restored, content);
    let s = user(
        s,
        vec![
            route(None),
            route(Some(1.)),
            Command::Lock {
                target: LockTarget::Track(TRACK),
            },
        ],
    )
    .session;
    assert_eq!(s.project.send(TRACK, bus).unwrap().tap, SendTap::Post);
    assert_eq!(
        run(s, Author::Agent("Producer".into()), vec![pre]).unwrap_err(),
        Refusal::Locked(LockTarget::Track(TRACK))
    );
}

#[test]
fn releasing_a_send_fader_cannot_reconnect_a_removed_send() {
    let bus = BusId(2);
    let route = |level| Command::SetSend {
        track: TRACK,
        bus,
        level,
    };
    let connected = user(
        session(),
        vec![
            Command::AddBus {
                name: "Verb".into(),
            },
            route(Some(1.0)),
        ],
    )
    .session;
    let release = Command::SetSendLevel {
        track: TRACK,
        bus,
        level: 0.25,
    };

    // If the fader wins, the later disconnect still removes the route.
    let adjusted = user(connected.clone(), vec![release.clone()]).session;
    assert_eq!(adjusted.project.track(TRACK).unwrap().sends[0].level, 0.25);
    let disconnect = |s| run(s, Author::Api, vec![route(None)]).unwrap().session;
    let removed_after_fader = disconnect(adjusted);
    assert!(
        removed_after_fader
            .project
            .track(TRACK)
            .unwrap()
            .sends
            .is_empty()
    );

    // A release already submitted when the other writer wins must be refused.
    let removed = disconnect(connected);
    assert!(
        matches!(
            run(removed.clone(), Author::User, vec![release]),
            Err(Refusal::Invalid(_))
        ),
        "the fader reconnected the removed send"
    );
    // The checkbox remains free to explicitly reconnect it.
    let reconnected = user(removed, vec![route(Some(1.0))]).session;
    assert_eq!(
        reconnected.project.track(TRACK).unwrap().sends[0].level,
        1.0
    );
}

#[test]
fn send_connections_keep_their_owners_on_either_side_of_a_pending_bar() {
    use crate::model::Send;
    use std::{sync::Arc, time::Duration};

    let wait = Duration::from_secs(2);
    let (h, _ports, _) = crate::conductor::spawn(session(), Box::new(|_| true));
    let (track, bus) = (TRACK, BusId(2));
    let route = |level| Command::SetSend { track, bus, level };
    let apply = |at, cmds| {
        h.submit(Transaction {
            author: Author::User,
            label: "test".into(),
            at,
            cmds,
        })
        .recv_timeout(wait)
        .unwrap()
        .unwrap()
    };
    let sides = || {
        let view = h.view();
        [3648.0, 3840.0].map(|tick| view.project_at(tick).send(track, bus).unwrap().clone())
    };
    apply(
        At::Now,
        vec![
            Command::AddBus {
                name: "Hall".into(),
            },
            Command::Play,
        ],
    );
    h.shared().clock.set(true, 3648.0);
    apply(At::NextBar, vec![Command::SetTempo { bpm: 115.0 }]);
    apply(At::Now, vec![route(Some(0.25))]);
    let [live, prepared] = sides();
    assert!(Arc::ptr_eq(&live.allocation, &prepared.allocation));

    // Saving preserves the route and level. Loading starts a fresh gesture owner.
    let saved = serde_json::to_value(&live).unwrap();
    assert_eq!(saved, serde_json::json!({"bus": 2, "level": 0.25}));
    let loaded: Send = serde_json::from_value(saved).unwrap();
    assert_eq!(loaded, live);
    assert!(!Arc::ptr_eq(&live.allocation, &loaded.allocation));

    apply(At::NextBar, vec![route(None), route(Some(0.25))]);
    let [old, new] = sides();
    assert!(Arc::ptr_eq(&old.allocation, &live.allocation));
    assert!(!Arc::ptr_eq(&old.allocation, &new.allocation));
    apply(At::Now, vec![route(Some(0.5))]);
    let [old_edited, new_edited] = sides();
    assert!(Arc::ptr_eq(&old.allocation, &old_edited.allocation));
    assert!(Arc::ptr_eq(&new.allocation, &new_edited.allocation));

    // One immediate reconnect now replaces both routes, despite their different owners.
    apply(At::Now, vec![route(None), route(Some(0.75))]);
    let [now, later] = sides();
    assert!(Arc::ptr_eq(&now.allocation, &later.allocation));
    assert!(!Arc::ptr_eq(&now.allocation, &new.allocation));
    assert!(!Arc::ptr_eq(&now.allocation, &old.allocation));

    h.undo().recv_timeout(wait).unwrap().unwrap();
    let restored = h.view().session.project.send(track, bus).unwrap().clone();
    assert!(Arc::ptr_eq(&restored.allocation, &new.allocation));
    h.redo().recv_timeout(wait).unwrap().unwrap();
    let restored = h.view().session.project.send(track, bus).unwrap().clone();
    assert!(Arc::ptr_eq(&restored.allocation, &now.allocation));
}

#[test]
fn the_master_gain_is_checked() {
    let s = user(session(), vec![Command::SetMasterGain { gain: 0.5 }]).session;
    assert_eq!(s.project.master.gain, 0.5);
    let loud = vec![Command::SetMasterGain { gain: 2.5 }];
    assert!(run(s, Author::User, loud).is_err());
}

#[test]
fn automation_is_sorted_checked_and_replaced() {
    let target = ParamTarget {
        insert: None,
        id: 1,
    };
    let point = |tick, value| AutoPoint { tick, value };
    let set = |points| Command::SetAutomation {
        allow_tail: false,
        clip: CLIP,
        target,
        points,
    };
    let s = user(
        session(),
        vec![set(vec![point(960, 1.0), point(0, 0.0), point(960, 0.5)])],
    )
    .session;
    let (_, clip) = s.project.clip(CLIP).unwrap();
    assert_eq!(
        clip.automation,
        [Automation {
            target,
            points: vec![point(0, 0.0), point(960, 0.5)],
        }],
        "sorted, and at one tick the last point given wins"
    );
    // A clip of two bars has 7680 ticks.
    assert!(run(s.clone(), Author::User, vec![set(vec![point(7680, 1.0)])]).is_err());
    let elsewhere = Command::SetAutomation {
        allow_tail: false,
        clip: CLIP,
        target: ParamTarget {
            insert: Some(InsertId(42)),
            id: 1,
        },
        points: vec![point(0, 1.0)],
    };
    let refused = run(s.clone(), Author::User, vec![elsewhere]);
    assert!(matches!(&refused, Err(Refusal::Invalid(m)) if m.contains("insert 42")));
    let s = user(s, vec![set(vec![])]).session;
    assert!(s.project.clip(CLIP).unwrap().1.automation.is_empty());
}

#[test]
fn automation_tails_are_an_explicit_option_of_the_named_command() {
    use crate::command::catalog::{COMMAND_TOOLS, from_named};
    use serde_json::json;

    let tool = &COMMAND_TOOLS["set_automation"];
    assert_eq!(
        tool.parameters["properties"]["allow_tail"]["type"],
        "boolean"
    );
    let mut args = json!({
        "clip": CLIP, "target": {"id": 1},
        "points": [{"tick": 0, "value": 0.0}, {"tick": 9600, "value": 1.0}]
    });
    let command = |a: &serde_json::Value| {
        from_named("set_automation", a.as_object().unwrap().clone()).unwrap()
    };
    let strict = command(&args);
    // Strict tool calls supply null for an omitted optional field.
    args["allow_tail"] = serde_json::Value::Null;
    assert_eq!(command(&args), strict);
    assert!(run(session(), Author::Api, vec![strict]).is_err());
    args["allow_tail"] = json!(true);
    let short = user(session(), vec![command(&args)]).session;
    let c = short.project.clip(CLIP).unwrap().1;
    assert_eq!(c.len, 7680);
    assert_eq!(c.automation[0].value_at(4800.0), Some(0.5));
    let grown = user(
        short,
        vec![Command::SetClipLength {
            clip: CLIP,
            len: 11520,
        }],
    );
    let c = grown.session.project.clip(CLIP).unwrap().1;
    assert_eq!(c.automation[0].points[1].tick, 9600);
    assert!(c.automation[0].points[1].tick < c.len);

    args["points"][1]["tick"] = json!(u32::MAX);
    assert!(run(session(), Author::Api, vec![command(&args)]).is_err());
    args["points"][1]["tick"] = json!(u32::MAX - 1);
    assert!(run(session(), Author::Api, vec![command(&args)]).is_ok());
    let mut invalid = command(&args);
    let Command::SetAutomation { points, .. } = &mut invalid else {
        unreachable!()
    };
    points[1].value = f64::NAN;
    assert!(run(session(), Author::Api, vec![invalid]).is_err());
}

#[test]
fn automation_runs_in_straight_lines_between_its_points() {
    let a = Automation {
        target: ParamTarget {
            insert: None,
            id: 1,
        },
        points: vec![
            AutoPoint {
                tick: 100,
                value: 0.0,
            },
            AutoPoint {
                tick: 300,
                value: 1.0,
            },
            AutoPoint {
                tick: 400,
                value: 0.5,
            },
        ],
    };
    assert_eq!(a.value_at(0.0), Some(0.0));
    assert_eq!(a.value_at(200.0), Some(0.5));
    assert_eq!(a.value_at(350.0), Some(0.75));
    assert_eq!(a.value_at(1_000.0), Some(0.5));
    let empty = Automation {
        points: Vec::new(),
        ..a
    };
    assert_eq!(empty.value_at(0.0), None);
}

#[test]
fn undoing_an_insert_parameter_restores_what_the_plugin_played() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use km_ipc::wire::ParamInfo;

    use crate::conductor::Handle;
    use crate::engine::params::Parameters;

    let (handle, _ports, _) = crate::conductor::spawn(session(), Box::new(|_| true));
    let submit = |cmds| {
        let tx = Transaction {
            author: Author::User,
            label: "test".into(),
            at: At::Now,
            cmds,
        };
        let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
        done.expect("the conductor answers").expect("it applies")
    };
    let done = submit(vec![
        add_insert(StripRef::Master, "clap:fx", None),
        add_insert(StripRef::Master, "clap:fx", None),
    ]);
    let [Created::Insert(dragged), Created::Insert(typed)] = done.created[..] else {
        panic!("{:?}", done.created);
    };
    let gain = ParamInfo {
        id: 1,
        name: "gain".into(),
        min: 0.0,
        max: 2.0,
        value: 1.0,
        ..ParamInfo::default()
    };
    let bank = || Arc::new(Parameters::new("clap:fx".into(), vec![gain.clone()]));
    let shared = handle.shared();
    shared.publish_insert_controls(
        &handle.view().session.project,
        [(dragged, bank()), (typed, bank())].into_iter(),
    );
    let gain_of = |handle: &Handle, insert| {
        let view = handle.view();
        let (_, _, i) = view.session.project.insert(insert).expect("the insert");
        i.params.get(&1).copied()
    };
    let set = |insert, value| Command::SetInsertParam {
        insert,
        id: 1,
        value,
    };

    // Turned in the plugin's own window from 1.5, after its bank was read.
    handle.user_edit("Set gain", set(dragged, 0.5), Some(1.5));
    let until = Instant::now() + Duration::from_secs(5);
    while gain_of(&handle, dragged) != Some(0.5) {
        assert!(Instant::now() < until, "the edit never landed");
        std::thread::sleep(Duration::from_millis(5));
    }
    let undone = handle.undo().recv_timeout(Duration::from_secs(5));
    assert_eq!(undone.unwrap().as_deref(), Some("Set gain"));
    assert_eq!(gain_of(&handle, dragged), Some(1.5));

    // Without a gesture, undo returns to the value the plugin reported.
    submit(vec![set(typed, 0.25)]);
    handle.undo().recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(gain_of(&handle, typed), Some(1.0));
}

#[test]
fn undo_and_redo_never_write_a_value_the_host_only_assumed() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use km_ipc::wire::ParamInfo;

    use crate::engine::params::Parameters;

    let (handle, _ports, _) = crate::conductor::spawn(session(), Box::new(|_| true));
    let submit = |cmds| {
        let tx = Transaction {
            author: Author::User,
            label: "test".into(),
            at: At::Now,
            cmds,
        };
        let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
        done.expect("the conductor answers").expect("it applies")
    };
    let done = submit(vec![add_insert(StripRef::Master, "lv2:fx", None)]);
    let [Created::Insert(insert)] = done.created[..] else {
        panic!("{:?}", done.created);
    };
    // An LV2 property the plugin has said nothing about: its declared
    // default, 0, is not what it plays.
    let volume = ParamInfo {
        id: 1,
        name: "volume".into(),
        max: 1.0,
        assumed: true,
        ..ParamInfo::default()
    };
    let bank = Arc::new(Parameters::new("lv2:fx".into(), vec![volume]));
    handle
        .shared()
        .publish_insert_controls(&handle.view().session.project, [(insert, bank)].into_iter());
    let volume_of = || {
        let view = handle.view();
        let (_, _, i) = view.session.project.insert(insert).expect("the insert");
        i.params.get(&1).copied()
    };
    let set = |value| Command::SetInsertParam {
        insert,
        id: 1,
        value,
    };
    let wait = |value| {
        let until = Instant::now() + Duration::from_secs(5);
        while volume_of() != value {
            assert!(Instant::now() < until, "the volume never became {value:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // Dragged in its own window from a value nobody knows: no start.
    handle.user_edit("Set volume", set(0.87), None);
    wait(Some(0.87));
    let undo = || handle.undo().recv_timeout(Duration::from_secs(5)).unwrap();
    let redo = || handle.redo().recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(undo().as_deref(), Some("Set volume"));
    assert_eq!(volume_of(), None, "undo wrote the assumed value");
    assert_eq!(redo().as_deref(), Some("Set volume"));
    assert_eq!(volume_of(), Some(0.87));
    assert_eq!(undo().as_deref(), Some("Set volume"));
    assert_eq!(volume_of(), None);

    // Typed, without a gesture: the same.
    submit(vec![set(0.25)]);
    assert_eq!(undo().as_deref(), Some("test"));
    assert_eq!(volume_of(), None);
}

#[test]
fn moving_onto_another_point_keeps_one_value_per_tick() {
    use crate::ui::automation::edit_points;

    let a = AutoPoint {
        tick: 0,
        value: -12.0,
    };
    let b = AutoPoint {
        tick: 60,
        value: 3.0,
    };
    let c = AutoPoint {
        tick: 120,
        value: -6.0,
    };
    let moved = AutoPoint {
        tick: c.tick,
        value: 2.5,
    };
    assert_eq!(
        edit_points(&[a, b, c], Some(b.tick), Some(moved)),
        [a, moved]
    );
    assert_eq!(edit_points(&[a], Some(a.tick), None), []);
}

#[test]
fn timeline_automation_follows_the_device_and_preserves_a_disabled_curve() {
    use crate::model::{AutomationMode, LaneTarget};
    use serde_json::json;
    let cmd = |target: serde_json::Value| {
        serde_json::from_value::<Command>(json!({
        "cmd":"set_timeline_automation","track":0,"target":target,
        "mode":"touch","points":[{"tick":100,"value":0.1},{"tick":0,"value":0.25,"curve":1.0},{"tick":100,"value":0.75}]
    })).unwrap()
    };
    let mut s = super::project_file_tests::full();
    let pan = cmd(json!({"kind":"pan"}));
    let instrument = cmd(json!({"kind":"parameter","id":13}));
    let insert = cmd(json!({"kind":"parameter","insert":3,"id":2}));
    let send = cmd(json!({"kind":"send","bus":2}));
    s = user(s, vec![pan.clone(), instrument.clone(), insert, send]).session;
    let switch = serde_json::from_value(
        json!({"cmd":"set_timeline_automation","track":0,"target":{"kind":"pan"},"enabled":false}),
    )
    .unwrap();
    s = user(s, vec![switch]).session;
    let lanes = &s.project.tracks[0].automation_lanes;
    assert_eq!(lanes.len(), 4);
    let p = &lanes[0];
    assert!(!p.enabled);
    assert_eq!(p.mode, AutomationMode::Touch);
    assert_eq!(p.value_at(50.), Some(0.625));
    assert_eq!(p.value_at(999.), Some(0.75));
    let mut invalid = pan;
    let Command::SetTimelineAutomation {
        points: Some(points),
        ..
    } = &mut invalid
    else {
        panic!()
    };
    points[1].value = 1.1;
    assert!(run(s.clone(), Author::User, vec![invalid]).is_err());
    let locked = user(
        s.clone(),
        vec![Command::Lock {
            target: LockTarget::Param {
                track: TRACK,
                id: 13,
            },
        }],
    )
    .session;
    assert!(matches!(
        run(locked, Author::Api, vec![instrument]),
        Err(Refusal::Locked(_))
    ));
    assert!(
        run(
            s.clone(),
            Author::Agent("Other".into()),
            vec![cmd(json!({"kind":"volume"}))]
        )
        .is_err()
    );
    assert!(
        run(
            s.clone(),
            Author::Agent("Bassist".into()),
            vec![cmd(json!({"kind":"volume"}))]
        )
        .is_ok()
    );
    assert!(
        run(
            s.clone(),
            Author::User,
            vec![cmd(json!({"kind":"parameter","insert":4,"id":2}))]
        )
        .is_err()
    );
    s = user(
        s,
        vec![
            Command::SetInstrument {
                track: TRACK,
                plugin: Some("new".into()),
            },
            Command::RemoveInsert {
                insert: InsertId(3),
            },
            Command::SetSend {
                track: TRACK,
                bus: BusId(2),
                level: None,
            },
        ],
    )
    .session;
    assert_eq!(s.project.tracks[0].automation_lanes.len(), 1);
    assert_eq!(
        s.project.tracks[0].automation_lanes[0].target,
        LaneTarget::Pan
    );
    assert!(run(s, Author::User, vec![cmd(json!({"kind":"send","bus":2}))]).is_err());
}

// ─── Riding Timeline automation ────────────────────────────────────────────
#[cfg(test)]
mod writing {
    use super::*;
    use crate::model::{AutomationMode, LanePoint, LaneTarget, LoopRegion};

    fn move_at(session: Session, at: u64, cmd: Command) -> Applied {
        apply_tx(
            session,
            &Transaction {
                author: Author::User,
                label: "Ride".into(),
                at: At::Now,
                cmds: vec![cmd],
            },
            at,
        )
        .unwrap()
    }

    fn line(mode: AutomationMode) -> Command {
        Command::SetTimelineAutomation {
            track: TRACK,
            target: LaneTarget::Volume,
            mode: Some(mode),
            enabled: None,
            points: Some(vec![
                LanePoint {
                    tick: 0,
                    value: 0.1,
                    curve: 0.6,
                },
                LanePoint {
                    tick: 400,
                    value: 0.9,
                    curve: 0.,
                },
            ]),
        }
    }

    fn start(mode: AutomationMode, looped: bool) -> Session {
        user(
            session(),
            vec![
                line(mode),
                Command::SetLoopRegion {
                    region: Some(LoopRegion {
                        start: 100,
                        end: 300,
                    }),
                },
                Command::SetLoopEnabled { enabled: looped },
                Command::ArmAutomation {
                    armed: true,
                    punch_in: true,
                    punch_out: true,
                },
                Command::PlayTimeline,
            ],
        )
        .session
    }
    fn ride(value: Option<f64>) -> Command {
        Command::TouchAutomation {
            track: TRACK,
            target: LaneTarget::Volume,
            value,
        }
    }

    #[test]
    fn modes_write_only_their_ranges_and_restore_the_curve_outside() {
        use AutomationMode::*;
        for mode in [Touch, Latch, Write] {
            let session = start(mode, false);
            let original = session.project.tracks[0].automation_lanes[0].clone();
            let rev = session.project.rev;
            let down = move_at(session, 150, ride(Some(1.6)));
            assert!(!down.edited);
            let up = move_at(down.session, 200, ride(None));
            assert!(!up.edited);
            let stop = move_at(up.session, 350, Command::Stop);
            assert!(stop.edited);
            assert_eq!(stop.session.project.rev, rev + 1);
            let written = &stop.session.project.tracks[0].automation_lanes[0];
            for t in 0..=401 {
                let t64 = f64::from(t);
                let want = if (150..if mode == Touch { 200 } else { 300 }).contains(&t) {
                    1.6
                } else if mode == Write && (100..150).contains(&t) {
                    1.
                } else {
                    original.value_at(t64).unwrap()
                };
                let actual = written.value_at(t64).unwrap();
                assert!(
                    (actual - want).abs() < 1e-10,
                    "{mode:?} at {t}: {actual} vs {want}"
                );
            }
        }
    }

    #[test]
    fn restarting_the_timeline_commits_the_previous_pass_before_recording_again() {
        let session = start(AutomationMode::Latch, false);
        let rev = session.project.rev;
        let down = move_at(session, 150, ride(Some(1.5))).session;
        let again = move_at(down, 200, Command::PlayTimeline);
        assert!(again.edited);
        assert_eq!(again.session.project.rev, rev + 1);
        assert!(again.session.perf.writing.is_some());
        let line = &again.session.project.tracks[0].automation_lanes[0];
        assert_eq!(line.value_at(160.), Some(1.5));
        assert!(line.value_at(200.).unwrap() < 1.);
    }

    #[test]
    fn loop_crossing_preserves_the_middle_and_empty_touch_is_not_an_edit() {
        let session = start(AutomationMode::Touch, true);
        let empty = move_at(session.clone(), 200, Command::Stop);
        assert!(!empty.edited);
        let down = move_at(session, 280, ride(Some(1.5))).session;
        let up = move_at(down, 320, ride(None)).session;
        {
            let written =
                up.perf
                    .writing
                    .as_ref()
                    .unwrap()
                    .written_ticks(TRACK, LaneTarget::Volume, 450);
            for tick in 0..400 {
                assert_eq!(
                    written(tick),
                    (100..120).contains(&tick) || (280..300).contains(&tick)
                );
            }
        }
        let saved = move_at(up, 450, Command::Stop).session;
        let line = &saved.project.tracks[0].automation_lanes[0];
        for t in [100., 119., 280., 299.] {
            assert_eq!(line.value_at(t), Some(1.5));
        }
        for t in [99., 120., 279., 300.] {
            assert!(line.value_at(t).unwrap() < 1.);
        }
    }

    #[test]
    fn an_automated_client_cannot_arm_touch_stop_or_replace_an_active_lane() {
        let session = start(AutomationMode::Touch, false);
        for who in [Author::Mcp, Author::Agent("Producer".into())] {
            for c in [
                ride(Some(1.)),
                Command::Stop,
                line(AutomationMode::Read),
                Command::ArmAutomation {
                    armed: false,
                    punch_in: false,
                    punch_out: false,
                },
            ] {
                assert!(run(session.clone(), who.clone(), vec![c]).is_err());
            }
            assert!(run(session.clone(), who, vec![Command::SetTempo { bpm: 92. }]).is_ok());
        }
    }
}
