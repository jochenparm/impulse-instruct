use std::sync::Arc;
use std::time::Duration;

use km_ipc::wire::ParamInfo;
use serde_json::{Value, json};

use crate::command::{At, Author, Command, Session, Transaction, apply};
use crate::conductor;
use crate::engine::params::Parameters;
use crate::midi::modulation::ControllerOutput;
use crate::model::modulation::{Envelope, Modulator, NoteGate, Shape, mod_value};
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
    use crate::model::modulation::ModTarget;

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
    let levels = &oscillator["properties"]["steps"]["items"];
    assert_eq!(levels["minimum"].as_f64(), Some(0.0));
    assert_eq!(levels["maximum"].as_f64(), Some(1.0));
    let sustain = &oscillator["$defs"]["Envelope"]["properties"]["sustain"];
    assert_eq!(sustain["minimum"].as_f64(), Some(0.0));
    assert_eq!(sustain["maximum"].as_f64(), Some(1.0));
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
fn random_samples_hold_for_whole_periods_and_can_be_recalled_out_of_order() {
    let source = Modulator {
        shape: Shape::Random,
        period_ticks: 120,
        ..Modulator::default()
    };
    let second = source.value_at(120.0);
    let first = source.value_at(0.0);
    assert_eq!(first, 0.8833108082136426); // First SplitMix64 sample at seed 0.
    assert_ne!(first, second);
    assert_eq!(second, source.value_at(239.999));
    assert_eq!(first, source.value_at(119.999));
    assert_eq!(source.value_at(-0.25), source.value_at(-120.0));
    let other = Modulator { seed: 1, ..source };
    assert_ne!(other.value_at(0.0), first);
}

#[test]
fn step_levels_loop_in_order_and_scale_to_the_target_range() {
    let source = Modulator {
        shape: Shape::Step,
        period_ticks: 10,
        min: -50.0,
        max: 50.0,
        steps: vec![0.25, 1.0, 0.0],
        ..Modulator::default()
    };
    for (tick, level) in [
        (-0.25, -50.0),
        (0.0, -25.0),
        (9.999, -25.0),
        (10.0, 50.0),
        (20.0, -50.0),
        (30.0, -25.0),
        (1_000.0, 50.0),
    ] {
        assert_eq!(source.value_at(tick), level);
    }
}

#[test]
fn envelope_releases_from_the_held_level_and_retriggers_at_the_floor() {
    let mut source = Modulator {
        shape: Shape::Envelope,
        min: 20.0,
        max: 100.0,
        envelope: Envelope {
            attack_ticks: 8,
            decay_ticks: 4,
            sustain: 0.25,
            release_ticks: 4,
        },
        ..Modulator::default()
    };
    let held = Some(NoteGate {
        triggered_at: 4.0,
        released_at: None,
    });
    let off = |tick| {
        Some(NoteGate {
            triggered_at: 4.0,
            released_at: Some(tick),
        })
    };
    assert_eq!(source.value_at(100.0), 20.0);
    for (tick, level) in [
        (0.0, 20.0),
        (4.0, 20.0),
        (8.0, 60.0),
        (12.0, 100.0),
        (14.0, 70.0),
        (16.0, 40.0),
        (100.0, 40.0),
    ] {
        assert_eq!(source.value_with_gate(tick, held), level);
    }
    assert_eq!(source.value_with_gate(6.0, off(8.0)), 40.0);
    assert_eq!(source.value_with_gate(8.0, off(8.0)), 60.0);
    assert_eq!(source.value_with_gate(10.0, off(8.0)), 40.0);
    assert_eq!(source.value_with_gate(16.0, off(14.0)), 45.0);
    assert_eq!(source.value_with_gate(22.0, off(20.0)), 30.0);
    assert_eq!(source.value_with_gate(24.0, off(20.0)), 20.0);
    let retrigger = Some(NoteGate {
        triggered_at: 21.0,
        released_at: None,
    });
    assert_eq!(source.value_with_gate(21.0, retrigger), 20.0);
    source.envelope = Envelope {
        attack_ticks: 0,
        decay_ticks: 0,
        release_ticks: 0,
        sustain: 0.25,
    };
    assert_eq!(source.value_with_gate(4.0, held), 40.0);
    assert_eq!(source.value_with_gate(8.0, off(8.0)), 20.0);
}

#[test]
fn legacy_lfos_keep_their_file_representation_and_each_new_shape_reopens() {
    use crate::projects::file::{Content, decode, encode};

    for shape in ["sine", "triangle", "square", "saw"] {
        let old = json!({"shape":shape, "period_ticks":960, "min":0.0, "max":100.0});
        let source: Modulator = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(source).unwrap(), old);
    }
    let mut s = setup();
    for (controller, setting) in [
        (70, json!({"shape":"random","seed":987})),
        (71, json!({"shape":"step","steps":[1,0,0.75]})),
        (
            72,
            json!({"shape":"envelope","envelope":{"attack_ticks":30,"sustain":0.25}}),
        ),
    ] {
        let mut v =
            serde_json::to_value(osc(json!({"kind":"cc","controller":controller}))).unwrap();
        v["modulator"]
            .as_object_mut()
            .unwrap()
            .extend(setting.as_object().unwrap().clone());
        s = apply(s, &cmd(v), &Author::User, 0).unwrap().0;
    }
    let content = Content::of(&s.project, &s.perf, vec![]);
    let bytes = encode(&content, None, false).unwrap();
    let read = decode(&bytes).unwrap().content;
    assert_eq!(read, content);
    let mods = &read.project.modulators;
    assert_eq!(mods[0].modulator.seed, 987);
    assert_eq!(mods[1].modulator.steps, [1.0, 0.0, 0.75]);
    assert_eq!(
        mods[2].modulator.envelope,
        Envelope {
            attack_ticks: 30,
            sustain: 0.25,
            ..Envelope::default()
        }
    );
}

#[test]
fn strict_tool_calls_can_pass_null_for_each_unused_setting() {
    use crate::command::catalog::from_named;

    let mut args = json!({
        "track": 0, "target": cc(),
        "modulator": {"shape":"sine", "period_ticks":960, "min":0.0, "max":100.0,
                      "seed":null, "steps":null, "envelope":null}
    });
    let named =
        |args: &Value| from_named("set_modulator", args.as_object().unwrap().clone()).unwrap();
    let Command::SetModulator {
        modulator: Some(lfo),
        ..
    } = named(&args)
    else {
        panic!("missing LFO")
    };
    assert_eq!(
        lfo,
        Modulator {
            max: 100.0,
            ..Modulator::default()
        }
    );
    args["modulator"]["shape"] = json!("envelope");
    args["modulator"]["envelope"] = json!({
        "attack_ticks":null, "decay_ticks":null, "sustain":0.8, "release_ticks":null
    });
    let Command::SetModulator {
        modulator: Some(adsr),
        ..
    } = named(&args)
    else {
        panic!("missing envelope")
    };
    assert_eq!(
        adsr.envelope,
        Envelope {
            sustain: 0.8,
            ..Envelope::default()
        }
    );
}

#[test]
fn commands_and_project_files_refuse_invalid_step_levels_and_sustain() {
    use crate::projects::file::{Content, decode, encode};

    let s = apply(setup(), &osc(cc()), &Author::User, 0).unwrap().0;
    let bytes = encode(&Content::of(&s.project, &s.perf, vec![]), None, false).unwrap();
    for setting in [
        json!({"shape":"step"}),
        json!({"shape":"step","steps":[]}),
        json!({"shape":"step","steps":[0,-0.01]}),
        json!({"shape":"step","steps":[1.01]}),
        json!({"shape":"envelope","envelope":{"sustain":1.1}}),
    ] {
        let mut v = serde_json::to_value(osc(cc())).unwrap();
        v["modulator"]
            .as_object_mut()
            .unwrap()
            .extend(setting.as_object().unwrap().clone());
        assert!(apply(s.clone(), &cmd(v.clone()), &Author::User, 0).is_err());
        let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
        doc["project"]["modulators"][0]["modulator"] = v["modulator"].take();
        assert!(decode(&serde_json::to_vec(&doc).unwrap()).is_err());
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
    use crate::midi::seq::Addr;
    let mut output = ControllerOutput::default();
    let mut sent = Vec::new();
    let a = Addr {
        client: 20,
        port: 0,
    };
    let b = Addr {
        client: 21,
        port: 0,
    };
    let track = TrackId(0);
    for (dest, value) in [
        (a, Some(0)),
        (a, Some(0)),
        (a, Some(50)),
        (a, None),
        (a, Some(50)),
        (b, Some(50)),
    ] {
        output.update(track, 74, value, Some((dest, 4)), |addr, ch, v| {
            sent.push((addr, ch, v));
            true
        });
    }
    assert_eq!(sent, [(a, 4, 0), (a, 4, 50), (a, 4, 50), (b, 4, 50)]);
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
