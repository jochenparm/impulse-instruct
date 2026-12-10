use std::sync::Arc;
use std::time::Duration;

use km_ipc::wire::ParamInfo;
use serde_json::{Value, json};

use crate::command::{At, Author, Command, Session, Transaction, apply};
use crate::conductor;
use crate::engine::params::Parameters;
use crate::midi::modulation::ControllerOutput;
use crate::model::modulation::{Shape, mod_value};
use crate::model::{Project, TrackId};
use crate::sequencer::render::{EventKind, Events, RenderState, compile_playback, render_block};

fn cmd(v: Value) -> Command {
    serde_json::from_value(v).unwrap()
}

fn setup() -> Session {
    let mut s = Session::default();
    for c in [
        json!({"cmd":"add_track","name":"Bass"}),
        json!({"cmd":"set_instrument","track":0,"plugin":"synth"}),
        json!({"cmd":"set_midi_out","track":0,"port":"Keys","channel":4}),
    ] {
        s = apply(s, &cmd(c), &Author::User, 0).unwrap().0;
    }
    s
}

fn osc(target: Value) -> Command {
    cmd(json!({"cmd":"set_modulator","track":0,"target":target,
        "modulator":{"shape":"triangle","period_ticks":960,"min":0.0,"max":100.0}}))
}

fn param() -> Value {
    json!({"kind":"param","id":9})
}
fn cc() -> Value {
    json!({"kind":"cc","controller":74})
}

#[test]
fn modulation_schema_advertises_the_playable_range() {
    use crate::model::modulation::{ModTarget, Modulator};

    let targets = schemars::schema_for!(ModTarget).to_value();
    let controller = targets["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|target| target.pointer("/properties/controller"))
        .unwrap();
    assert_eq!(controller["maximum"].as_f64(), Some(127.0));

    let oscillator = schemars::schema_for!(Modulator).to_value();
    assert_eq!(
        oscillator["properties"]["period_ticks"]["minimum"].as_f64(),
        Some(1.0)
    );
}

#[test]
fn shapes_repeat_both_ways_and_reach_their_midpoints() {
    for (shape, quarter, half) in [
        (Shape::Sine, 0.5, 1.0),
        (Shape::Triangle, 0.5, 1.0),
        (Shape::Saw, 0.25, 0.5),
        (Shape::Square, 0.0, 1.0),
    ] {
        for cycle in [-1.0, 0.0, 1.0] {
            assert_eq!(mod_value(shape, cycle), 0.0);
            assert!((mod_value(shape, cycle + 0.25) - quarter).abs() < 1e-12);
            assert_eq!(mod_value(shape, cycle + 0.5), half);
        }
    }
}

#[test]
fn changes_follow_locks_ownership_and_plugin_lifetime() {
    let agent = Author::Agent("Player".into());
    let mut s = setup();
    Arc::make_mut(&mut s.project.tracks[0]).owner = Some("Player".into());
    assert!(apply(s.clone(), &osc(param()), &Author::Agent("Other".into()), 0).is_err());
    assert!(apply(s.clone(), &osc(cc()), &agent, 0).is_err());
    assert!(
        apply(
            s.clone(),
            &osc(json!({"kind":"param","id":9,"insert":42})),
            &Author::User,
            0
        )
        .is_err()
    );
    for (key, value) in [
        ("period_ticks", json!(0)),
        ("max", json!(128)),
        ("min", json!(111)),
    ] {
        let mut v = serde_json::to_value(osc(cc())).unwrap();
        v["modulator"][key] = value;
        assert!(apply(s.clone(), &cmd(v), &Author::User, 0).is_err());
    }
    s = apply(s, &osc(param()), &agent, 0).unwrap().0;
    s = apply(s, &osc(param()), &agent, 0).unwrap().0;
    assert_eq!(s.project.modulators.len(), 1);
    let lock = cmd(json!({"cmd":"lock","target":{"kind":"param","id":{"track":0,"id":9}}}));
    s = apply(s, &lock, &Author::User, 0).unwrap().0;
    assert!(apply(s.clone(), &osc(param()), &agent, 0).is_err());
    s = apply(s, &osc(cc()), &Author::User, 0).unwrap().0;
    let round_trip: Project =
        serde_json::from_value(serde_json::to_value(&s.project).unwrap()).unwrap();
    assert_eq!(round_trip, s.project);
    let mut old = serde_json::to_value(&s.project).unwrap();
    old.as_object_mut().unwrap().remove("modulators");
    assert!(
        serde_json::from_value::<Project>(old)
            .unwrap()
            .modulators
            .is_empty()
    );
    let remove = cmd(json!({"cmd":"set_instrument","track":0,"plugin":null}));
    s = apply(s, &remove, &Author::User, 0).unwrap().0;
    assert_eq!(s.project.modulators.len(), 1); // The track's CC lane survives.
    s = apply(
        s,
        &cmd(json!({"cmd":"remove_track","track":0})),
        &Author::User,
        0,
    )
    .unwrap()
    .0;
    assert!(s.project.modulators.is_empty());
}

#[test]
fn render_drives_a_parameter_without_clips_and_releases_it_at_the_switch_sample() {
    let base = setup();
    let s = apply(base.clone(), &osc(param()), &Author::User, 0)
        .unwrap()
        .0;
    let snap = compile_playback(&s.project, &s.perf, None);
    let next = compile_playback(&base.project, &base.perf, Some(250));
    let mut state = RenderState::default();
    state.play_from(240.0);
    let mut events = Events::with_capacity(16);
    render_block(&snap, Some(&next), &mut state, 32, 1920.0, &mut events);
    let events: Vec<_> = events
        .as_slice()
        .iter()
        .map(|e| {
            let EventKind::ModParam {
                insert: None,
                id: 9,
                value,
            } = e.kind
            else {
                panic!("{e:?}")
            };
            (e.frame, value)
        })
        .collect();
    assert_eq!(events, [(0, Some(50.0)), (10, None)]);
}

#[test]
fn controller_follows_the_tracks_port_and_deduplicates_between_changes() {
    let mut s = apply(setup(), &osc(cc()), &Author::User, 0).unwrap().0;
    let mut output = ControllerOutput::default();
    let mut sent = Vec::new();
    for tick in [None, Some(0.0), Some(0.5), Some(240.0), None, Some(240.0)] {
        output.update(&s.project, tick, |dest, c, v| {
            sent.push((dest.port.clone(), dest.channel, c, v))
        });
    }
    let dest = Arc::make_mut(&mut s.project.tracks[0])
        .midi_out
        .as_mut()
        .unwrap();
    dest.port = "Rack".into();
    output.update(&s.project, Some(240.0), |dest, c, v| {
        sent.push((dest.port.clone(), dest.channel, c, v))
    });
    assert_eq!(
        sent,
        [
            ("Keys".into(), 4, 74, 0),
            ("Keys".into(), 4, 74, 50),
            ("Keys".into(), 4, 74, 50),
            ("Rack".into(), 4, 74, 50)
        ]
    );
}

#[test]
fn live_parameter_metadata_bounds_the_oscillator_and_snaps_each_value_to_steps() {
    let (h, _ports, _) = conductor::spawn(setup(), Box::new(|_| true));
    let bank = Arc::new(Parameters::new(
        "synth".into(),
        vec![ParamInfo {
            id: 9,
            min: 0.0,
            max: 100.0,
            value: 25.0,
            steps: 4,
            automatable: true,
            ..Default::default()
        }],
    ));
    h.shared()
        .publish_controls(std::iter::once((TrackId(0), bank.clone())));
    let submit = |cmd: Command| {
        h.submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: "mod".into(),
            cmds: vec![cmd],
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
    };
    submit(osc(param())).unwrap();
    let mut v = serde_json::to_value(osc(param())).unwrap();
    for max in [85.0, 101.0] {
        v["modulator"]["max"] = json!(max);
        assert!(submit(cmd(v.clone())).is_err());
    }
    assert!(submit(osc(json!({"kind":"param","id":88}))).is_err());
    let changed = h
        .submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: "replace and modulate".into(),
            cmds: vec![
                cmd(json!({"cmd":"set_instrument","track":0,"plugin":"other"})),
                osc(param()),
            ],
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert!(changed.is_err()); // The old instrument's parameter bank belongs to "synth".

    assert_eq!(bank.modulated(9, Some(40.0)), Some(50.0));
    assert_eq!(bank.modulated(9, None), Some(25.0));
    assert!(bank.preview(9, 75.0));
    assert_eq!(bank.modulated(9, None), Some(75.0));
    assert_eq!(bank.modulated(9, Some(101.0)), None);
}
