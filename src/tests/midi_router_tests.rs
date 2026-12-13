// ─── tests/midi_router_tests.rs ──────────────────────────────────────────────
// Routes resolved against the ports there are: by name, through a replug,
// waiting for missing ports, and letting go of their notes when they change.

use std::collections::BTreeMap;

use crate::midi::router::{End, PortInfo, Table, is_network};
use crate::midi::seq::Addr;
use crate::model::routing::{Action, Endpoint, Match, Msg, Route, RouteId, Rule};

fn addr(client: i32, port: i32) -> Addr {
    Addr { client, port }
}

fn keystation(client: i32) -> PortInfo {
    PortInfo::new(
        "Keystation",
        "Keystation MIDI 1",
        addr(client, 0),
        true,
        true,
    )
}

fn synth() -> PortInfo {
    PortInfo::new("Synth", "Synth In", addr(28, 0), false, true)
}

fn port(name: &str) -> Endpoint {
    Endpoint::Port { name: name.into() }
}

fn virtual_port(name: &str) -> Endpoint {
    Endpoint::Virtual { name: name.into() }
}

fn route(id: u32, from: Endpoint, to: Endpoint, then: Vec<Action>) -> Route {
    let rules = match then.is_empty() {
        true => Vec::new(),
        false => vec![Rule {
            when: Match::default(),
            then,
        }],
    };
    Route {
        id: RouteId(id),
        from,
        to,
        rules,
        enabled: true,
    }
}

fn on(key: u8) -> Msg {
    Msg::NoteOn {
        channel: 0,
        key,
        velocity: 100,
    }
}

fn off(key: u8) -> Msg {
    Msg::NoteOff {
        channel: 0,
        key,
        velocity: 0,
    }
}

#[test]
fn each_armed_track_records_only_its_selected_input_and_keeps_route_processing() {
    use crate::midi::router::Outcome;
    use crate::model::{Arming, RecordInput, TrackId};

    let ports = [keystation(24), keystation(25)];
    let tracks = [TrackId(1), TrackId(2), TrackId(3), TrackId(4)];
    let [free, routed, named, layered] = tracks;
    let routes = [free, routed, named].map(|track| {
        route(
            track.0,
            port("24:0"),
            Endpoint::Track { track },
            vec![Action::Transpose { semitones: -12 }],
        )
    });
    let mut arms = Arming::default();
    arms.tracks.extend(tracks);
    arms.inputs.insert(routed, RecordInput::Routed);
    arms.inputs.insert(
        named,
        RecordInput::Port {
            name: "24:0".into(),
        },
    );
    let compile = |arms: &Arming| Table::compile_inputs(&[], &routes, &ports, &tracks, None, arms);
    let table = compile(&arms);
    let mut held = BTreeMap::new();
    let mut delivered = vec![];
    let mut visit = |port: &PortInfo| {
        table.visit(
            &mut held,
            &End::Port(port.addr()),
            on(60),
            |path, outcome| {
                let Outcome::Passed(msg) = outcome else {
                    panic!("unexpected filter")
                };
                delivered.push((path.to.clone(), msg, table.records(path)));
            },
        );
        std::mem::take(&mut delivered)
    };
    assert_eq!(
        visit(&ports[0]),
        [
            (End::Track(free), on(48), false),
            (End::Track(routed), on(48), true),
            (End::Track(named), on(48), true),
        ]
    );
    assert_eq!(
        visit(&ports[1]),
        [
            (End::Track(free), on(60), true),
            (End::Track(layered), on(60), true),
        ]
    );
    arms.tracks.remove(&layered);
    let next = compile(&arms);
    let mut ends = vec![];
    table.retire(&next, false, &mut held, &mut ends);
    assert_eq!(ends, [(End::Track(layered), off(60))]);
    ends.clear();
    next.deliver(&mut held, &End::Port(ports[1].addr()), off(60), &mut ends);
    assert_eq!(ends, [(End::Track(free), off(60))]);
}

#[test]
fn a_named_recording_input_follows_its_name_and_never_falls_back_to_free_inputs() {
    use crate::model::{Arming, RecordInput, TrackId};
    let track = TrackId(9);
    let mut arms = Arming::default();
    arms.tracks.insert(track);
    arms.inputs.insert(
        track,
        RecordInput::Port {
            name: "Keys:Input".into(),
        },
    );
    let compile =
        |ports: &[PortInfo]| Table::compile_inputs(&[], &[], ports, &[track], None, &arms);
    assert!(compile(&[keystation(24)]).sources().is_empty());
    for client in [24, 35] {
        let keys = PortInfo::new("Keys", "Input", addr(client, 1), true, false);
        assert_eq!(
            compile(&[keystation(22), keys]).sources(),
            [addr(client, 1)].into()
        );
    }
}

#[test]
fn releasing_one_branch_leaves_the_other_and_never_plays_a_new_route() {
    let ports = [keystation(24), synth()];
    let keys = End::Port(addr(24, 0));
    let routes = [
        route(1, port("Keystation"), port("Synth"), vec![]),
        route(
            2,
            port("Keystation"),
            virtual_port("Bass"),
            vec![Action::Transpose { semitones: -12 }],
        ),
        route(3, port("Keystation"), virtual_port("Pad"), vec![]),
    ];
    let before = Table::compile(&[], &routes[..2], &ports, &[], None);
    let after = Table::compile(&[], &routes, &ports, &[], None);
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    before.deliver(&mut held, &keys, on(60), &mut out);
    assert_eq!(out.len(), 2);
    out.clear();
    before.retire(&after, false, &mut held, &mut out);
    assert!(after.released_output(&mut held, &End::Port(addr(28, 0)), 0, 60));
    assert!(after.sounding(&held, &keys, 0, 60));
    after.reserve_release(&mut held, &keys, 0, 60);
    after.deliver(&mut held, &keys, off(60), &mut out);
    after.reserve_release(&mut held, &keys, 0, 60);
    assert!(!after.sounding(&held, &keys, 0, 60));
    after.deliver(&mut held, &keys, off(60), &mut out);
    assert_eq!(out, [(End::Virtual("Bass".into()), off(48))]);
}

#[test]
fn arming_routes_only_unclaimed_inputs_and_releases_notes_when_their_route_changes() {
    use crate::model::TrackId;

    let tracks = [TrackId(3), TrackId(4)];
    let ports = [keystation(24), synth()];
    let keys = End::Port(addr(24, 0));
    let compile = |studio: &[Route], project: &[Route], armed| {
        Table::compile(studio, project, &ports, &tracks, armed)
    };
    let armed = Some(tracks[0]);
    let mut disabled = route(0, port("Keystation"), port("Synth"), vec![]);
    disabled.enabled = false;
    let fallback = compile(&[disabled], &[], armed);
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    fallback.deliver(&mut held, &keys, on(60), &mut out);
    assert_eq!(out, [(End::Track(tracks[0]), on(60))]);
    assert_eq!(
        fallback.sources().into_iter().collect::<Vec<_>>(),
        [addr(24, 0)]
    );

    let drop = route(0, port("24:0"), port("Synth"), vec![Action::Drop]);
    let missing = route(0, port("Keystation"), port("Unplugged synth"), vec![]);
    for explicit in [
        compile(&[], &[drop], armed),
        compile(&[missing], &[], armed),
    ] {
        out.clear();
        explicit.deliver(&mut BTreeMap::new(), &keys, on(60), &mut out);
        assert!(out.is_empty());
        fallback.retire(&explicit, false, &mut held.clone(), &mut out);
        assert_eq!(out, [(End::Track(tracks[0]), off(60))]);
    }
    let rearmed = compile(&[], &[], Some(tracks[1]));
    out.clear();
    fallback.retire(&rearmed, false, &mut held, &mut out);
    rearmed.deliver(&mut held, &keys, on(63), &mut out);
    assert_eq!(
        out,
        [
            (End::Track(tracks[0]), off(60)),
            (End::Track(tracks[1]), on(63))
        ]
    );

    let unplugged = Table::compile(&[], &[], &[], &tracks, Some(tracks[1]));
    out.clear();
    rearmed.retire(&unplugged, false, &mut held, &mut out);
    assert_eq!(out, [(End::Track(tracks[1]), off(63))]);
    assert!(unplugged.sources().is_empty());
}

#[test]
fn releasing_a_key_after_rearming_leaves_the_other_keyboards_note_sounding() {
    use crate::model::TrackId;

    let tracks = [TrackId(3), TrackId(4)];
    let ports = [keystation(24), keystation(25)];
    let first = End::Port(ports[0].addr());
    let second = End::Port(ports[1].addr());
    let old = Table::compile(&[], &[], &ports, &tracks, Some(tracks[0]));
    let new = Table::compile(&[], &[], &ports, &tracks, Some(tracks[1]));
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    old.deliver(&mut held, &first, on(69), &mut out);
    old.retire(&new, false, &mut held, &mut out);
    new.deliver(&mut held, &second, on(69), &mut out);
    new.deliver(&mut held, &first, off(69), &mut out);
    assert_eq!(
        out,
        [
            (End::Track(tracks[0]), on(69)),
            (End::Track(tracks[0]), off(69)),
            (End::Track(tracks[1]), on(69)),
        ]
    );
    out.clear();
    new.deliver(&mut held, &second, off(69), &mut out);
    assert_eq!(out, [(End::Track(tracks[1]), off(69))]);
}

#[test]
fn an_explicit_route_ignores_the_key_up_already_sent_to_the_armed_track() {
    use crate::model::TrackId;

    let track = TrackId(3);
    let ports = [keystation(24), synth()];
    let from = End::Port(ports[0].addr());
    let synth = End::Port(ports[1].addr());
    let old = Table::compile(&[], &[], &ports, &[track], Some(track));
    let up = route(
        0,
        port("Keystation"),
        port("Synth"),
        vec![Action::Transpose { semitones: 12 }],
    );
    let new = Table::compile(&[up], &[], &ports, &[track], Some(track));
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    old.deliver(&mut held, &from, on(60), &mut out);
    out.clear();
    old.retire(&new, false, &mut held, &mut out);
    new.deliver(&mut held, &from, off(60), &mut out);
    assert_eq!(out, [(End::Track(track), off(60))]);
    out.clear();
    new.deliver(&mut held, &from, on(60), &mut out);
    new.deliver(&mut held, &from, off(60), &mut out);
    new.deliver(&mut held, &from, off(62), &mut out);
    assert_eq!(
        out,
        [
            (synth.clone(), on(72)),
            (synth.clone(), off(72)),
            (synth, off(74))
        ]
    );
}

fn cc(channel: u8, controller: u8, value: u8) -> Msg {
    Msg::Control {
        channel,
        controller,
        value,
    }
}

#[test]
fn disarm_and_rearm_centre_only_an_outstanding_bend() {
    use crate::model::TrackId;

    let tracks = [TrackId(3), TrackId(4)];
    let ports = [keystation(24)];
    let from = End::Port(ports[0].addr());
    let old = Table::compile(&[], &[], &ports, &tracks, Some(tracks[0]));
    let bend = |value| Msg::PitchBend { channel: 9, value };
    for arm in [None, Some(tracks[1])] {
        let next = Table::compile(&[], &[], &ports, &tracks, arm);
        for value in [-8192, 8191] {
            let mut held = BTreeMap::new();
            let mut out = Vec::new();
            old.deliver(&mut held, &from, bend(value), &mut out);
            assert_eq!(out, [(End::Track(tracks[0]), bend(value))]);
            out.clear();
            old.retire(&next, false, &mut held, &mut out);
            assert_eq!(out, [(End::Track(tracks[0]), bend(0))]);
            out.clear();
            next.deliver(&mut held, &from, bend(0), &mut out);
            assert!(out.is_empty(), "old release reached the new track");
            if let Some(track) = arm {
                next.deliver(&mut held, &from, bend(value), &mut out);
                next.deliver(&mut held, &from, bend(0), &mut out);
                next.retire(&Table::default(), false, &mut held, &mut out);
                assert_eq!(
                    out,
                    [
                        (End::Track(track), bend(value)),
                        (End::Track(track), bend(0))
                    ]
                );
            }
        }
    }
}

#[test]
fn a_retiring_keyboard_does_not_centre_a_shared_track_until_the_last_owner_leaves() {
    use crate::model::TrackId;

    let tracks = [TrackId(3)];
    let ports = [keystation(24), keystation(25)];
    let both = Table::compile(&[], &[], &ports, &tracks, Some(tracks[0]));
    let one = Table::compile(&[], &[], &ports[1..], &tracks, Some(tracks[0]));
    for reset in [false, true] {
        let mut held = BTreeMap::new();
        let mut out = Vec::new();
        for (port, channel) in ports.iter().zip([2, 3]) {
            both.deliver(
                &mut held,
                &End::Port(port.addr()),
                Msg::PitchBend {
                    channel,
                    value: 500,
                },
                &mut out,
            );
        }
        out.clear();
        both.retire(&one, false, &mut held, &mut out);
        assert!(out.is_empty());
        if reset {
            one.deliver(
                &mut held,
                &End::Port(ports[1].addr()),
                cc(3, 121, 0),
                &mut out,
            );
            out.clear();
        }
        one.retire(&Table::default(), false, &mut held, &mut out);
        if reset {
            assert!(out.is_empty());
        } else {
            assert_eq!(
                out,
                [(
                    End::Track(tracks[0]),
                    Msg::PitchBend {
                        channel: 3,
                        value: 0
                    }
                )]
            );
        }
    }
}

#[test]
fn rearming_releases_held_pedals_after_key_up_and_spares_the_new_track() {
    use crate::model::TrackId;

    let tracks = [TrackId(3), TrackId(4)];
    let ports = [keystation(24)];
    let from = End::Port(ports[0].addr());
    let old = Table::compile(&[], &[], &ports, &tracks, Some(tracks[0]));
    let new = Table::compile(&[], &[], &ports, &tracks, Some(tracks[1]));
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    for msg in [on(60), cc(1, 64, 127), cc(1, 66, 64), off(60)] {
        old.deliver(&mut held, &from, msg, &mut out);
    }
    out.clear();
    old.retire(&new, false, &mut held, &mut out);
    for msg in [
        cc(1, 64, 11),
        cc(1, 66, 0),
        cc(1, 69, 33),
        cc(1, 64, 87),
        cc(1, 64, 22),
    ] {
        new.deliver(&mut held, &from, msg, &mut out);
    }
    new.retire(&Table::default(), false, &mut held, &mut out);
    assert_eq!(
        out,
        [
            (End::Track(tracks[0]), cc(1, 64, 0)),
            (End::Track(tracks[0]), cc(1, 66, 0)),
            (End::Track(tracks[1]), cc(1, 69, 33)),
            (End::Track(tracks[1]), cc(1, 64, 87)),
            (End::Track(tracks[1]), cc(1, 64, 22)),
        ]
    );
}

#[test]
fn a_replaced_route_releases_its_remapped_pedal_and_consumes_the_old_input_up() {
    let ports = [keystation(24), synth()];
    let from = End::Port(ports[0].addr());
    let to = End::Port(ports[1].addr());
    let old = Table::compile(
        &[route(
            0,
            port("Keystation"),
            port("Synth"),
            vec![
                Action::Channel { channel: 7 },
                Action::ToControl { controller: 66 },
            ],
        )],
        &[],
        &ports,
        &[],
        None,
    );
    let unchanged_ends = Table::compile(
        &[route(0, port("Keystation"), port("Synth"), vec![])],
        &[],
        &ports,
        &[],
        None,
    );
    let new = Table::compile(
        &[route(
            0,
            port("Keystation"),
            virtual_port("monitor"),
            vec![],
        )],
        &[],
        &ports,
        &[],
        None,
    );
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    old.deliver(&mut held, &from, cc(2, 1, 99), &mut out);
    old.retire(&unchanged_ends, false, &mut held, &mut out);
    unchanged_ends.retire(&new, false, &mut held, &mut out);
    new.deliver(&mut held, &from, cc(2, 1, 32), &mut out);
    new.deliver(&mut held, &from, cc(2, 1, 18), &mut out);
    assert_eq!(
        out,
        [
            (to.clone(), cc(7, 66, 99)),
            (to, cc(7, 66, 0)),
            (End::Virtual("monitor".into()), cc(2, 1, 18))
        ]
    );
}

#[test]
fn editing_rules_retires_the_old_pedal_but_keeps_the_held_note() {
    use crate::model::routing::{Kind, Range};

    let ports = [keystation(24), keystation(25), synth()];
    let from = End::Port(ports[0].addr());
    let other = End::Port(ports[1].addr());
    let destination = End::Port(ports[2].addr());
    let compile = |controller, semitones| {
        let mut playing = route(
            0,
            port("24:0"),
            port("Synth"),
            vec![Action::Transpose { semitones }],
        );
        playing.rules[0].when.kinds = Some(vec![Kind::Note]);
        playing.rules[0].then.push(Action::Emit {
            message: cc(0, 69, 127),
        });
        playing.rules.push(Rule {
            when: Match {
                controllers: Some(Range { lo: 1, hi: 1 }),
                ..Match::default()
            },
            then: vec![Action::ToControl { controller }],
        });
        Table::compile(
            &[playing, route(1, port("25:0"), port("Synth"), vec![])],
            &[],
            &ports,
            &[],
            None,
        )
    };
    let old = compile(64, 12);
    let next = compile(74, -12);
    for other_holds in [false, true] {
        let mut held = BTreeMap::new();
        let mut out = Vec::new();
        old.deliver(&mut held, &from, on(60), &mut out);
        old.deliver(&mut held, &from, cc(0, 1, 120), &mut out);
        if other_holds {
            old.deliver(&mut held, &other, cc(0, 64, 100), &mut out);
        }
        out.clear();
        old.retire(&next, false, &mut held, &mut out);
        assert_eq!(
            out,
            if other_holds {
                vec![]
            } else {
                vec![(destination.clone(), cc(0, 64, 0))]
            }
        );
        out.clear();
        next.deliver(&mut held, &from, cc(0, 1, 11), &mut out);
        next.deliver(&mut held, &from, off(60), &mut out);
        next.deliver(&mut held, &from, cc(0, 1, 84), &mut out);
        next.deliver(&mut held, &from, cc(0, 1, 28), &mut out);
        assert_eq!(
            out,
            [
                (destination.clone(), off(72)),
                (destination.clone(), cc(0, 69, 0)),
                (destination.clone(), cc(0, 74, 84)),
                (destination.clone(), cc(0, 74, 28)),
            ]
        );
    }
}

#[test]
fn shared_pedal_ownership_follows_the_destinations_channel_semantics() {
    use crate::model::TrackId;

    let track = TrackId(0);
    let ports = [keystation(24), keystation(25), synth()];
    let a = End::Port(ports[0].addr());
    let b = End::Port(ports[1].addr());
    for (dest, end, other_channel, shared) in [
        (Endpoint::Track { track }, End::Track(track), 8, true),
        (port("Synth"), End::Port(ports[2].addr()), 1, true),
        (port("Synth"), End::Port(ports[2].addr()), 8, false),
    ] {
        let routes = [
            route(0, port("24:0"), dest.clone(), vec![]),
            route(1, port("25:0"), dest, vec![]),
        ];
        let both = Table::compile(&routes, &[], &ports, &[track], None);
        let surviving = Table::compile(&routes[1..], &[], &ports, &[track], None);
        let mut held = BTreeMap::new();
        let mut out = Vec::new();
        both.deliver(&mut held, &a, cc(1, 64, 127), &mut out);
        both.deliver(&mut held, &b, cc(other_channel, 64, 100), &mut out);
        out.clear();
        // Both normal and route-generated pedal ups must respect the other player.
        both.deliver(&mut held, &a, cc(1, 64, 31), &mut out);
        assert_eq!(
            out,
            if shared {
                vec![]
            } else {
                vec![(end.clone(), cc(1, 64, 31))]
            }
        );
        both.deliver(&mut held, &a, cc(1, 64, 127), &mut out);
        out.clear();
        both.retire(&surviving, false, &mut held, &mut out);
        assert_eq!(
            out,
            if shared {
                vec![]
            } else {
                vec![(end.clone(), cc(1, 64, 0))]
            }
        );
        out.clear();
        surviving.deliver(&mut held, &b, cc(other_channel, 64, 17), &mut out);
        surviving.retire(&Table::default(), false, &mut held, &mut out);
        assert_eq!(out, [(end, cc(other_channel, 64, 17))]);
    }
}

#[test]
fn retiring_a_pedal_rule_keeps_the_continuing_thru_routes_original_controller() {
    let ports = [keystation(24), synth()];
    let from = End::Port(ports[0].addr());
    let routes = [
        route(
            0,
            port("Keystation"),
            port("Synth"),
            vec![Action::ToControl { controller: 64 }],
        ),
        route(1, port("Keystation"), virtual_port("monitor"), vec![]),
    ];
    let old = Table::compile(&routes, &[], &ports, &[], None);
    let next = Table::compile(&routes[1..], &[], &ports, &[], None);
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    old.deliver(&mut held, &from, cc(2, 1, 90), &mut out);
    out.clear();
    old.retire(&next, false, &mut held, &mut out);
    next.deliver(&mut held, &from, cc(2, 1, 0), &mut out);
    assert_eq!(
        out,
        [
            (End::Port(ports[1].addr()), cc(2, 64, 0)),
            (End::Virtual("monitor".into()), cc(2, 1, 0)),
        ]
    );
}

#[test]
fn reset_all_controllers_clears_the_shared_tracks_pedal_owners() {
    use crate::model::TrackId;

    let track = TrackId(0);
    let ports = [keystation(24), keystation(25)];
    let from = End::Port(ports[0].addr());
    let other = End::Port(ports[1].addr());
    let table = Table::compile(&[], &[], &ports, &[track], Some(track));
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    table.deliver(&mut held, &from, cc(1, 66, 127), &mut out);
    table.deliver(&mut held, &other, cc(3, 121, 0), &mut out);
    out.clear();
    table.deliver(&mut held, &other, cc(3, 66, 11), &mut out);
    table.retire(&Table::default(), false, &mut held, &mut out);
    assert_eq!(out, [(End::Track(track), cc(3, 66, 11))]);
}

#[test]
fn a_route_follows_its_port_by_name_through_a_replug() {
    let up = vec![route(
        0,
        port("Keystation"),
        port("Synth:Synth In"),
        vec![Action::Transpose { semitones: 12 }],
    )];
    let table = Table::compile(&up, &[], &[keystation(24), synth()], &[], None);
    assert!(table.routes[0].live, "{:?}", table.routes);
    assert_eq!(
        table.sources().into_iter().collect::<Vec<_>>(),
        [addr(24, 0)]
    );
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    table.deliver(&mut held, &End::Port(addr(24, 0)), on(60), &mut out);
    assert_eq!(out, [(End::Port(addr(28, 0)), on(72))]);

    // Unplugged and back as another client: the held note ends first.
    let replugged = Table::compile(&up, &[], &[keystation(32), synth()], &[], None);
    out.clear();
    table.retire(&replugged, false, &mut held, &mut out);
    assert_eq!(out, [(End::Port(addr(28, 0)), off(72))]);
    assert_eq!(
        replugged.sources().into_iter().collect::<Vec<_>>(),
        [addr(32, 0)]
    );
    out.clear();
    replugged.deliver(&mut held, &End::Port(addr(24, 0)), on(60), &mut out);
    assert!(out.is_empty(), "the old address carries nothing");
}

#[test]
fn a_route_waits_for_missing_ports_while_its_virtual_port_stays() {
    let routes = [
        route(0, virtual_port("Lower"), port("Missing Synth"), vec![]),
        // An output-only port cannot be a source.
        route(1, port("Synth"), port("Keystation"), vec![]),
        route(2, port("24:0"), port("28:0"), vec![]),
        route(3, port("99:0"), port("28:0"), vec![]),
    ];
    let mut off_route = route(4, virtual_port("Spare"), port("Synth"), vec![]);
    off_route.enabled = false;
    let mut project = routes.to_vec();
    project.push(off_route);
    let table = Table::compile(&[], &project, &[keystation(24), synth()], &[], None);
    let state = |id: u32| {
        let r = table.routes.iter().find(|r| r.id == RouteId(id)).unwrap();
        (r.live, r.missing.clone())
    };
    assert_eq!(state(0), (false, vec![port("Missing Synth")]));
    assert_eq!(state(1), (false, vec![port("Synth")]));
    assert_eq!(state(2), (true, vec![]));
    assert_eq!(state(3), (false, vec![port("99:0")]));
    assert_eq!(state(4), (false, vec![]), "off, not missing anything");
    let virtuals: Vec<&str> = table.virtuals.iter().map(String::as_str).collect();
    assert_eq!(virtuals, ["Lower", "Spare"]);
}

#[test]
fn one_source_feeds_the_studio_routes_first_then_the_project_s() {
    let studio = [route(
        0,
        port("Keystation"),
        port("Synth"),
        vec![Action::Channel { channel: 1 }],
    )];
    let project = [route(0, port("Keystation"), virtual_port("Copy"), vec![])];
    let table = Table::compile(&studio, &project, &[keystation(24), synth()], &[], None);
    let mut out = Vec::new();
    let from = End::Port(addr(24, 0));
    table.deliver(&mut BTreeMap::new(), &from, on(64), &mut out);
    let to_synth = Msg::NoteOn {
        channel: 1,
        key: 64,
        velocity: 100,
    };
    assert_eq!(
        out,
        [
            (End::Port(addr(28, 0)), to_synth),
            (End::Virtual("Copy".into()), on(64)),
        ]
    );
}

#[test]
fn a_route_that_stops_ends_its_notes_but_new_rules_do_not() {
    let up = vec![route(0, virtual_port("Keys"), port("Synth"), vec![])];
    let ports = [synth()];
    let table = Table::compile(&[], &up, &ports, &[], None);
    let (mut held, mut out) = (BTreeMap::new(), Vec::new());
    let keys = End::Virtual("Keys".into());
    table.deliver(&mut held, &keys, on(48), &mut out);

    let mut transposed = up.clone();
    transposed[0].rules = vec![Rule {
        when: Match::default(),
        then: vec![Action::Transpose { semitones: 7 }],
    }];
    let next = Table::compile(&[], &transposed, &ports, &[], None);
    out.clear();
    table.retire(&next, false, &mut held, &mut out);
    assert!(out.is_empty(), "the same ends keep their notes");
    // Its note-off still ends the note as it was played.
    next.deliver(&mut held, &keys, off(48), &mut out);
    assert_eq!(out, [(End::Port(addr(28, 0)), off(48))]);

    next.deliver(&mut held, &keys, on(50), &mut out);
    let mut stopped = transposed.clone();
    stopped[0].enabled = false;
    let last = Table::compile(&[], &stopped, &ports, &[], None);
    out.clear();
    next.retire(&last, false, &mut held, &mut out);
    assert_eq!(out, [(End::Port(addr(28, 0)), off(57))]);
    assert!(held.is_empty());
}

#[test]
fn opening_a_project_releases_project_notes_and_preserves_studio_thru() {
    use crate::model::TrackId;

    let track = TrackId(0);
    let studio = [
        route(0, port("Keystation"), port("Synth"), vec![]),
        route(1, port("Keystation"), Endpoint::Track { track }, vec![]),
    ];
    let project = [route(
        0,
        port("Keystation"),
        virtual_port("monitor"),
        vec![],
    )];
    let ports = [keystation(24), synth()];
    let table = Table::compile(&studio, &project, &ports, &[track], None);
    let from = End::Port(addr(24, 0));
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    table.deliver(&mut held, &from, on(60), &mut out);
    assert_eq!(out.len(), 3);

    // Every route key and endpoint is identical in the newly opened project.
    out.clear();
    table.retire(&table, true, &mut held, &mut out);
    assert_eq!(
        out,
        [
            (End::Track(track), off(60)),
            (End::Virtual("monitor".into()), off(60))
        ]
    );

    // The physical release belongs only to the studio-to-synth note still sounding.
    out.clear();
    table.deliver(&mut held.clone(), &from, off(60), &mut out);
    assert_eq!(out, [(End::Port(addr(28, 0)), off(60))]);
    out.clear();
    table.retire(&Table::default(), false, &mut held, &mut out);
    assert_eq!(out, [(End::Port(addr(28, 0)), off(60))]);
}

#[test]
fn rtpmidid_ports_are_network_sessions() {
    let session = PortInfo::new("rtpmidid", "studio-mac", addr(130, 1), true, true);
    assert!(session.network);
    assert_eq!(session.name, "rtpmidid:studio-mac");
    assert!(!keystation(24).network);
}

#[test]
fn the_studio_file_round_trips_renumbered_and_refuses_bad_routes() {
    use crate::midi::studio::{self, Studio};
    let dir = std::env::temp_dir().join(format!("km-studio-test-{}", std::process::id()));
    let file = dir.join("studio.json");
    assert_eq!(studio::load(&file), Ok(Studio::default()), "no file yet");

    let routes = vec![
        route(7, port("Keystation"), virtual_port("Lower"), vec![]),
        route(7, virtual_port("Upper"), port("Synth"), vec![]),
    ];
    let saved = Studio {
        routes,
        ..Studio::default()
    }
    .checked()
    .unwrap();
    let ids: Vec<u32> = saved.routes.iter().map(|r| r.id.0).collect();
    assert_eq!(ids, [0, 1]);
    studio::save(&file, &saved).unwrap();
    assert_eq!(studio::load(&file), Ok(saved));
    assert!(!file.with_extension("json.partial").exists());

    std::fs::write(
        &file,
        r#"{"routes": [{"id": 0, "from": {"kind": "port", "name": "A"},
        "to": {"kind": "port", "name": "A"}, "rules": [], "enabled": true}]}"#,
    )
    .unwrap();
    let why = studio::load(&file).unwrap_err();
    assert!(
        why.contains("studio route 0") && why.contains("to itself"),
        "{why}"
    );
    std::fs::write(&file, "not json").unwrap();
    assert!(studio::load(&file).unwrap_err().contains("is not a studio"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rtpmidid_and_its_named_instances_are_network_sessions() {
    for client in ["rtpmidid", "rtpmidi P23-loop-peer", "rtpmidi studio-pc"] {
        assert!(is_network(client), "{client}");
    }
    for client in [
        "rtpmidi",
        "rtpmidi ",
        "rtpmidix studio",
        "Rtpmidi studio",
        "my rtpmidi x",
    ] {
        assert!(!is_network(client), "{client}");
    }
    let peer = PortInfo::new("rtpmidi P23-loop-peer", "Network", addr(130, 0), true, true);
    assert!(peer.network && peer.name == "rtpmidi P23-loop-peer:Network");
}

#[test]
fn a_route_can_end_at_a_track_that_exists_but_not_start_at_one() {
    use crate::model::TrackId;
    let to_track = route(
        0,
        port("Keystation"),
        Endpoint::Track { track: TrackId(3) },
        vec![],
    );
    let ports = [keystation(24)];
    let table = Table::compile(
        &[],
        std::slice::from_ref(&to_track),
        &ports,
        &[TrackId(3)],
        None,
    );
    let mut out = Vec::new();
    table.deliver(
        &mut BTreeMap::new(),
        &End::Port(addr(24, 0)),
        on(60),
        &mut out,
    );
    assert_eq!(out, [(End::Track(TrackId(3)), on(60))]);
    let gone = Table::compile(&[], std::slice::from_ref(&to_track), &ports, &[], None);
    assert_eq!(
        gone.routes[0].missing,
        [Endpoint::Track { track: TrackId(3) }]
    );

    let from_track = route(
        1,
        Endpoint::Track { track: TrackId(3) },
        port("Keystation"),
        vec![],
    );
    let why = from_track.check().unwrap_err();
    assert!(why.contains("cannot send MIDI into a route"), "{why}");
}
