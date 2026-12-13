//! The device chain's model (`ui::next::devices`): what a strip's chain
//! holds, and the one step each gesture on it is.

use std::path::PathBuf;
use std::time::Duration;

use km_ipc::wire::{Format, ParamInfo, PluginDesc};

use super::engine_tests::{
    DELAY, OCTAVE, PLAIN, SINE, delay_entry, octave_entry, plain_entry, sine_entry,
};
use crate::agent::profile::{Entry as Wanted, Group, Profile};
use crate::command::{At, Author, Command, Created, Session, Transaction, apply_tx};
use crate::conductor;
use crate::engine::registry::{Entry, Registry};
use crate::model::{InsertId, MAX_INSERTS, ModTarget, Modulator, StripRef, TrackId};
use crate::ui::next::devices::{self, Device, Gesture, Place};

const OTHER: &str = "clap:test.other";
const TRACK: TrackId = TrackId(0);
const STRIP: StripRef = StripRef::Track { track: TRACK };
const WAIT: Duration = Duration::from_secs(2);

fn registry() -> Registry {
    let path = PathBuf::from("test.clap");
    let other = Entry {
        key: OTHER.into(),
        format: Format::Clap,
        path: path.clone(),
        desc: PluginDesc {
            name: "Other Synth".into(),
            is_instrument: true,
            has_editor: true,
            ..PluginDesc::default()
        },
    };
    Registry::with(vec![
        octave_entry(path.clone()),
        sine_entry(path.clone()),
        delay_entry(path.clone()),
        plain_entry(path),
        other,
    ])
}

fn applied(session: Session, cmds: Vec<Command>) -> Session {
    let tx = Transaction {
        author: Author::User,
        label: "setup".into(),
        at: At::Now,
        cmds,
    };
    apply_tx(session, &tx, 0)
        .expect("the setup applies")
        .session
}

fn modulator(min: f64) -> Modulator {
    Modulator {
        min,
        ..Modulator::default()
    }
}

/// A track playing the test instrument through the delay and the plain
/// effect (bypassed), the instrument's parameter 1 and the delay's 2
/// modulated, and a bus with a delay of its own.
fn session() -> (Session, [InsertId; 3]) {
    let session = applied(
        Session::default(),
        vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TRACK,
                plugin: Some(SINE.into()),
            },
            Command::AddBus {
                name: "Room".into(),
            },
        ],
    );
    let bus = session.project.buses[0].id;
    let add = |strip, plugin: &str| Command::AddInsert {
        strip,
        plugin: plugin.into(),
        at: None,
    };
    let bus_strip = StripRef::Bus { bus };
    let session = applied(
        session,
        vec![add(STRIP, DELAY), add(STRIP, PLAIN), add(bus_strip, DELAY)],
    );
    let ids: Vec<InsertId> = (session.project.inserts(STRIP).unwrap().iter())
        .chain(session.project.inserts(bus_strip).unwrap().iter())
        .map(|i| i.id)
        .collect();
    let session = applied(
        session,
        vec![
            Command::BypassInsert {
                insert: ids[1],
                bypass: true,
            },
            Command::SetModulator {
                track: TRACK,
                target: ModTarget::Param {
                    insert: None,
                    id: 1,
                },
                modulator: Some(modulator(0.1)),
            },
            Command::SetModulator {
                track: TRACK,
                target: ModTarget::Param {
                    insert: Some(ids[0]),
                    id: 2,
                },
                modulator: Some(modulator(0.2)),
            },
        ],
    );
    (session, [ids[0], ids[1], ids[2]])
}

/// The names in `strip`'s chain after `gesture`, which must be one step.
fn after(session: &Session, gesture: Option<Gesture>, strip: StripRef) -> Vec<String> {
    let gesture = gesture.expect("a step");
    assert_eq!(gesture.cmds.len(), 1, "{gesture:?}");
    let project = apply_tx(session.clone(), &gesture.transaction(), 0)
        .expect("the step applies")
        .session
        .project;
    let chain = devices::chain(&project, strip, &registry());
    chain.into_iter().map(|d| d.name).collect()
}

#[test]
fn a_chain_lists_the_instrument_then_the_inserts_with_their_modulators() {
    let (session, [delay, plain, on_bus]) = session();
    let project = &session.project;
    let shown = |chain: Vec<Device>| -> Vec<(Place, String, bool, Vec<u32>)> {
        let ids = |d: &Device| d.modulators.iter().map(|(id, _)| *id).collect();
        chain
            .iter()
            .map(|d| (d.place, d.name.clone(), d.bypass, ids(d)))
            .collect()
    };
    let track = devices::chain(project, STRIP, &registry());
    assert_eq!(
        shown(track.clone()),
        [
            (
                Place::Instrument(TRACK),
                "KM Test Sine".into(),
                false,
                vec![1]
            ),
            (Place::Insert(delay), "KM Test Delay".into(), false, vec![2]),
            (Place::Insert(plain), "KM Test Plain".into(), true, vec![]),
        ]
    );
    assert_eq!(track[0].modulators[0].1, modulator(0.1));
    let bus = StripRef::Bus {
        bus: project.buses[0].id,
    };
    let bus = devices::chain(project, bus, &registry());
    assert_eq!(
        shown(bus),
        [(Place::Insert(on_bus), "KM Test Delay".into(), false, vec![])]
    );
    let without = Registry::with(vec![sine_entry(PathBuf::from("test.clap"))]);
    let missing = &devices::chain(project, STRIP, &without)[1];
    assert_eq!((missing.name.as_str(), missing.installed), (DELAY, false));
}

#[test]
fn a_gap_drop_creates_the_track_and_its_device_in_one_step() {
    let registry = registry();
    for (gap, plugin) in [(0, SINE), (1, DELAY), (2, OCTAVE)] {
        let session = applied(
            Session::default(),
            ["Bass", "Lead"]
                .map(|name| Command::AddTrack {
                    name: name.into(),
                    role: None,
                })
                .into(),
        );
        let (h, _ports, _) = conductor::spawn_with_registry(session, registry.clone());
        let frame = h.view();
        if gap == 1 {
            // Renaming a neighbor replaces the track Arc, but keeps its allocation.
            h.submit(Transaction {
                author: Author::Api,
                label: "Rename Bass".into(),
                at: At::Now,
                cmds: vec![Command::RenameTrack {
                    track: frame.session.project.tracks[0].id,
                    name: "Sub".into(),
                }],
            })
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        }
        let before = h.view();
        let tracks = before.session.project.tracks.clone();
        let done = devices::drop_between_tracks(
            &h,
            frame.epoch(),
            &frame.session.project,
            &registry,
            gap,
            plugin,
        )
        .unwrap()
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
        let after = h.view();
        assert_eq!(after.history_cursor, before.history_cursor + 1);
        let made = &after.session.project.tracks[gap];
        assert_eq!(done.created.first(), Some(&Created::Track(made.id)));
        assert_eq!(made.name, registry.get(plugin).unwrap().desc.name);
        if plugin == SINE {
            assert_eq!(made.instrument.as_ref().unwrap().plugin, SINE);
            assert!(made.inserts.is_empty());
        } else {
            assert!(made.instrument.is_none());
            assert_eq!(made.inserts.len(), 1);
            assert_eq!(made.inserts[0].plugin, plugin);
            assert_eq!(made.inserts[0].midi_effect, plugin == OCTAVE);
        }
        let mut unchanged = after.session.project.tracks.clone();
        unchanged.remove(gap);
        assert_eq!(unchanged, tracks);
        assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
        assert_eq!(h.view().session.project.tracks, tracks);
        assert!(h.redo().recv_timeout(WAIT).unwrap().is_some());
        assert_eq!(
            h.view().session.project.tracks,
            after.session.project.tracks
        );
    }
}

#[test]
fn a_gap_drop_refuses_a_replaced_neighbor_and_a_reopened_frame() {
    let registry = registry();
    let (h, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let add = || {
        h.submit(Transaction {
            author: Author::Api,
            label: "Lead".into(),
            at: At::Now,
            cmds: vec![Command::AddTrack {
                name: "Lead".into(),
                role: None,
            }],
        })
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap()
    };
    add();
    let frame = h.view();
    let drop = |gap| {
        devices::drop_between_tracks(
            &h,
            frame.epoch(),
            &frame.session.project,
            &registry,
            gap,
            SINE,
        )
        .unwrap()
        .recv_timeout(WAIT)
        .unwrap()
    };
    assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
    add();
    let replacement = h.view();
    assert_eq!(
        replacement.session.project.tracks,
        frame.session.project.tracks
    );
    assert_eq!(
        replacement.session.project.next_id,
        frame.session.project.next_id
    );
    assert!(drop(0).is_err());
    assert!(drop(1).is_err());
    assert_eq!(
        h.view().session.project.rev,
        replacement.session.project.rev
    );
    h.open(frame.session.clone(), vec![], Author::Api, "Reopen")
        .recv_timeout(WAIT)
        .unwrap();
    assert!(drop(0).is_err());
    assert_eq!(h.view().session.project.tracks.len(), 1);
}

#[test]
fn a_refused_gap_drop_cannot_leave_an_empty_track() {
    let registry = registry();
    let (h, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| false));
    let frame = h.view();
    let drop = |gap, plugin: &str| {
        devices::drop_between_tracks(
            &h,
            frame.epoch(),
            &frame.session.project,
            &registry,
            gap,
            plugin,
        )
    };
    assert!(drop(1, SINE).is_none());
    assert!(drop(0, "missing").is_none());
    for plugin in [SINE, DELAY, OCTAVE] {
        assert!(
            drop(0, plugin)
                .unwrap()
                .recv_timeout(WAIT)
                .unwrap()
                .is_err()
        );
        let current = h.view();
        assert!(current.session.project.tracks.is_empty());
        assert_eq!(current.session.project.rev, frame.session.project.rev);
        assert_eq!(current.history_cursor, frame.history_cursor);
    }
}

#[test]
fn a_plugin_dropped_into_a_chain_lands_where_it_was_dropped() {
    let (session, _) = session();
    let (project, registry) = (&session.project, registry());
    let drop = |plugin, at| devices::drop_plugin(project, &registry, STRIP, plugin, at);
    let names = |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
    let (sine, delay, plain) = ("KM Test Sine", "KM Test Delay", "KM Test Plain");
    // Between the instrument and the delay; before the instrument, which
    // keeps its place; at the end.
    assert_eq!(
        after(&session, drop(PLAIN, 1), STRIP),
        names(&[sine, plain, delay, plain])
    );
    assert_eq!(
        after(&session, drop(DELAY, 0), STRIP),
        names(&[sine, delay, delay, plain])
    );
    assert_eq!(
        after(&session, drop(DELAY, 3), STRIP),
        names(&[sine, delay, plain, delay])
    );
    let replace = drop(OTHER, 2).unwrap();
    assert_eq!(replace.label, "Replace the instrument with Other Synth");
    assert_eq!(
        after(&session, Some(replace), STRIP),
        names(&["Other Synth", delay, plain])
    );

    let bus = StripRef::Bus {
        bus: project.buses[0].id,
    };
    assert_eq!(devices::drop_plugin(project, &registry, bus, SINE, 0), None);
    assert_eq!(drop("clap:not.here", 1), None);
    let full = applied(
        session.clone(),
        (0..MAX_INSERTS - 2)
            .map(|_| Command::AddInsert {
                strip: STRIP,
                plugin: PLAIN.into(),
                at: None,
            })
            .collect(),
    );
    let refused = devices::drop_plugin(&full.project, &registry, STRIP, DELAY, 1);
    assert_eq!(refused, None, "a chain holds {MAX_INSERTS}");

    // Onto a track in Scenes or the Timeline: an effect goes at the end,
    // and an empty track plays an instrument.
    let on_track = devices::drop_on_track(project, &registry, TRACK, DELAY);
    assert_eq!(
        after(&session, on_track, STRIP),
        names(&[sine, delay, plain, delay])
    );
    let empty = applied(
        session.clone(),
        vec![Command::AddTrack {
            name: "Keys".into(),
            role: None,
        }],
    );
    let keys = empty.project.tracks[1].id;
    let play = devices::drop_on_track(&empty.project, &registry, keys, OTHER).unwrap();
    assert_eq!(play.label, "Play with Other Synth");
    let keys = StripRef::Track { track: keys };
    assert_eq!(after(&empty, Some(play), keys), names(&["Other Synth"]));
}

#[test]
fn a_midi_effect_stays_ahead_of_the_instrument_in_a_mixed_chain() {
    let (session, [delay, plain, _]) = session();
    let registry = registry();
    let load = |strip| devices::drop_plugin(&session.project, &registry, strip, OCTAVE, 3);
    assert!(load(StripRef::Master).is_none());
    assert!(
        load(StripRef::Bus {
            bus: session.project.buses[0].id
        })
        .is_none()
    );

    let gesture = load(STRIP).unwrap();
    assert!(matches!(
        gesture.cmds.as_slice(),
        [Command::AddMidiEffect {
            track: TRACK,
            at: Some(0),
            ..
        }]
    ));
    let session = applied(session, gesture.cmds);
    let p = &session.project;
    let midi = p.inserts(STRIP).unwrap()[0].id;
    let places: Vec<_> = devices::chain(p, STRIP, &registry)
        .into_iter()
        .map(|d| d.place)
        .collect();
    assert_eq!(
        places,
        [
            Place::Insert(midi),
            Place::Instrument(TRACK),
            Place::Insert(delay),
            Place::Insert(plain)
        ]
    );
    let drag = |id, gap| devices::move_insert(p, &registry, STRIP, id, gap);
    assert!(drag(midi, 4).is_none());
    assert!(drag(delay, 0).is_none());
    assert_eq!(
        after(&session, drag(plain, 0), STRIP),
        [
            "MIDI · KM Test Octave",
            "KM Test Sine",
            "KM Test Plain",
            "KM Test Delay"
        ]
    );

    // Drop a second effect on the instrument's far side. Reordering
    // the two MIDI devices uses their own gap numbers.
    let gesture = devices::drop_on_track(p, &registry, TRACK, OCTAVE).unwrap();
    let session = applied(session, gesture.cmds);
    let gesture = devices::move_insert(&session.project, &registry, STRIP, midi, 4).unwrap();
    let session = applied(session, gesture.cmds);
    assert_eq!(session.project.inserts(STRIP).unwrap()[1].id, midi);
}

#[test]
fn an_insert_dragged_along_its_chain_moves_there_and_nowhere_else() {
    let (session, [delay, plain, on_bus]) = session();
    let (project, registry) = (&session.project, registry());
    let drag = |insert, at| devices::move_insert(project, &registry, STRIP, insert, at);
    let (sine, d, p) = ("KM Test Sine", "KM Test Delay", "KM Test Plain");
    // The same card accepts either edge: left preserves this order, right moves past it.
    let (left, right) = (
        devices::drop_gap(2, 49.0, 50.0),
        devices::drop_gap(2, 51.0, 50.0),
    );
    assert_eq!(drag(delay, left), None);
    assert_eq!(after(&session, drag(delay, right), STRIP), [sine, p, d]);
    assert_eq!(after(&session, drag(plain, 1), STRIP), [sine, p, d]);
    assert_eq!(after(&session, drag(plain, 0), STRIP), [sine, p, d]);
    // Before itself or just after itself is where it is.
    for at in [1, 2] {
        assert_eq!(drag(delay, at), None, "at {at}");
    }
    assert_eq!(
        drag(on_bus, 1),
        None,
        "the bus's delay is not in this chain"
    );
}

#[test]
fn bypass_removal_and_modulators_are_one_step_each() {
    let (session, _) = session();
    let (project, registry) = (&session.project, registry());
    let chain = devices::chain(project, STRIP, &registry);
    let (instrument, delay, plain) = (&chain[0], &chain[1], &chain[2]);

    let pass = devices::bypass(&registry, delay).unwrap();
    assert_eq!(pass.label, "Bypass KM Test Delay");
    let back = devices::bypass(&registry, plain).unwrap();
    assert_eq!(back.label, "Use KM Test Plain again");
    let silence = devices::bypass(&registry, instrument).unwrap();
    let bypassed = |gesture: Gesture| {
        let project = apply_tx(session.clone(), &gesture.transaction(), 0)
            .unwrap()
            .session
            .project;
        let chain = devices::chain(&project, STRIP, &registry);
        chain.iter().map(|d| d.bypass).collect::<Vec<_>>()
    };
    assert_eq!(bypassed(pass), [false, true, true]);
    assert_eq!(bypassed(silence), [true, false, true]);
    assert_eq!(bypassed(back), [false, false, false]);

    let removed = devices::remove(project, &registry, instrument);
    assert_eq!(
        after(&session, removed, STRIP),
        ["KM Test Delay", "KM Test Plain"]
    );
    let removed = devices::remove(project, &registry, delay);
    assert_eq!(
        after(&session, removed, STRIP),
        ["KM Test Sine", "KM Test Plain"]
    );

    let param = |id, value| ParamInfo {
        id,
        name: format!("p{id}"),
        min: 0.0,
        max: 1.0,
        value,
        ..ParamInfo::default()
    };
    let target = ModTarget::Param {
        insert: Some(project.tracks[0].inserts[1].id),
        id: 3,
    };
    let attach = devices::modulation(
        TRACK,
        target,
        "p3",
        Some(devices::parameter_range(&param(3, 0.9), 0.9)),
    );
    assert_eq!(attach.label, "Modulate p3");
    let Command::SetModulator {
        modulator: Some(m), ..
    } = &attach.cmds[0]
    else {
        panic!("{attach:?}");
    };
    assert!((m.min - 0.65).abs() < 1e-9 && m.max == 1.0, "{m:?}");
    let project = apply_tx(session.clone(), &attach.transaction(), 0)
        .unwrap()
        .session
        .project;
    let on_plain = &devices::chain(&project, STRIP, &registry)[2].modulators;
    assert_eq!(on_plain.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [3]);
    let detach = devices::modulation(
        TRACK,
        ModTarget::Param {
            insert: None,
            id: 1,
        },
        "p1",
        None,
    );
    assert_eq!(
        detach.cmds,
        [Command::SetModulator {
            track: TRACK,
            target: ModTarget::Param {
                insert: None,
                id: 1
            },
            modulator: None,
        }]
    );
}

#[test]
fn a_device_shows_one_parameter_of_each_role_first() {
    let reported: Vec<ParamInfo> = (1..=12)
        .map(|id| ParamInfo {
            id,
            name: if id == 12 {
                "-".into()
            } else {
                format!("p{id}")
            },
            ..ParamInfo::default()
        })
        .collect();
    let group = |role: &str, ids: &[u32]| Group {
        role: role.into(),
        params: ids
            .iter()
            .map(|&id| Wanted {
                id,
                name: format!("p{id}"),
                what: String::new(),
            })
            .collect(),
    };
    let profile = |groups| Profile {
        plugin: SINE.into(),
        name: "KM Test Sine".into(),
        summary: String::new(),
        groups,
    };
    let roles = profile(vec![
        group("Oscillators", &[1, 2, 3]),
        group("Filter", &[4]),
        group("Envelopes", &[5, 6, 99]),
    ]);
    assert_eq!(
        devices::first_params(Some(&roles), &reported),
        [1, 4, 5, 2, 6, 3]
    );
    let many = profile(vec![group("All", &[11, 10, 9, 8, 7, 6, 5, 4, 3])]);
    assert_eq!(
        devices::first_params(Some(&many), &reported),
        [11, 10, 9, 8, 7, 6, 5, 4]
    );
    // Without a profile: the first named ones.
    let named: Vec<u32> = (1..=8).collect();
    assert_eq!(devices::first_params(None, &reported), named);
    assert_eq!(devices::first_params(None, &reported[8..]), [9, 10, 11]);
}

#[test]
fn the_user_can_remove_a_saved_modulator_when_its_insert_is_missing() {
    let (mut session, _) = session();
    let target = ModTarget::Param {
        insert: Some(InsertId(999)),
        id: 2,
    };
    let original = session.project.modulators.clone();
    session.project.modulators.push(crate::model::Modulation {
        track: TRACK,
        target,
        modulator: modulator(0.1),
    });
    let remove = devices::modulation(TRACK, target, "Unavailable parameter", None).transaction();
    assert_eq!(
        apply_tx(session.clone(), &remove, 0)
            .expect("remove the saved orphan")
            .session
            .project
            .modulators,
        original
    );
    let set = devices::modulation(TRACK, target, "Unavailable parameter", Some(modulator(0.3)))
        .transaction();
    assert!(
        apply_tx(session, &set, 0).is_err(),
        "new edits still require a valid slot"
    );
}
