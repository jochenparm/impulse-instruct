// Project files, the engine's side: every plugin state of a project out of
// the supervisor for saving, and into it when a project is opened.

use std::sync::Arc;

use km_ipc::wire::ParamInfo;

use super::*;
use crate::command::{Created, Refusal};
use crate::engine::params::Parameters;
use crate::engine::supervisor::SlotKey;
use crate::model::modulation::Shape;
use crate::model::{ModTarget, Modulator};

impl Rig {
    /// Add the test delay to `strip` and wait until it runs.
    fn insert_delay(&mut self, strip: StripRef) -> InsertId {
        let done = self.submit(vec![Command::AddInsert {
            strip,
            plugin: DELAY.into(),
            at: None,
        }]);
        let Some(Created::Insert(insert)) = done.created.first().copied() else {
            panic!("no insert created: {:?}", done.created);
        };
        let slot = SlotKey::Insert { insert };
        self.wait_for("the delay to run", |s| {
            s.iter()
                .any(|i| i.slot == slot && i.state == SlotState::Running)
        });
        insert
    }

    fn rev(&self) -> u64 {
        self.handle.view().session.project.rev
    }

    /// Open `session` with `states` in place of the project, as a project
    /// file would; the revision it got.
    fn open(&self, session: Session, states: Vec<supervisor::Seed>) -> u64 {
        let opened = self.handle.open(session, states, Author::User, "Open");
        opened.recv_timeout(Duration::from_secs(5)).expect("opened")
    }
}

#[test]
fn a_saved_project_holds_every_plugin_state_of_its_revision() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let on_track = rig.insert_delay(StripRef::Track { track: TRACK });
    let done = rig.submit(vec![Command::AddBus {
        name: "Echo".into(),
    }]);
    let Some(Created::Bus(bus)) = done.created.first().copied() else {
        panic!("no bus created: {:?}", done.created);
    };
    let on_bus = rig.insert_delay(StripRef::Bus { bus });
    let on_master = rig.insert_delay(StripRef::Master);
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 1.0))
        .unwrap();

    let rev = rig.rev();
    let states = rig.supervisor.project_states(rev).unwrap();
    let slots: Vec<(SlotKey, &str)> = states.iter().map(|(k, p, _)| (*k, p.as_str())).collect();
    let instrument = SlotKey::Instrument { track: TRACK };
    let mut expected = vec![(instrument, SINE)];
    for insert in [on_track, on_bus, on_master] {
        expected.push((SlotKey::Insert { insert }, DELAY));
    }
    expected.sort();
    assert_eq!(slots, expected);
    let sine = states.iter().find(|(k, ..)| *k == instrument).unwrap();
    assert_eq!(sine.2, sine_state(0.25, 1.0));

    let moved = rig.supervisor.project_states(rev + 1).unwrap_err();
    assert!(moved.contains(&format!("revision {rev}")), "{moved}");
}

#[test]
fn an_opened_project_sounds_from_its_saved_states_and_nothing_before() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let instrument = SlotKey::Instrument { track: TRACK };
    rig.supervisor
        .set_state(TRACK, sine_state(0.25, 0.0))
        .unwrap();
    let saved_session = rig.handle.view().session.clone();
    let saved = rig.supervisor.project_states(rig.rev()).unwrap();

    // Played on: the same plugin in the same slot sounds otherwise now.
    rig.supervisor
        .set_state(TRACK, sine_state(0.75, 0.0))
        .unwrap();
    let rev = rig.open(saved_session.clone(), saved.clone());
    let now = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(now, saved, "the running sine took its saved state");
    let bar = rig.play(BAR / 128 + 1);
    let tone = &bar[BAR / 2..];
    assert!((peak(tone) - 0.25).abs() < 1e-3, "peak {}", peak(tone));

    // A project without states: the sine starts from its defaults.
    let rev = rig.open(saved_session.clone(), Vec::new());
    let fresh = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(
        fresh,
        [(instrument, SINE.to_string(), sine_state(0.5, 0.0))]
    );

    // A removed plugin's state stays with the project it was removed from.
    rig.supervisor
        .set_state(TRACK, sine_state(0.75, 0.0))
        .unwrap();
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    rig.wait_for("the sine to go", |s| s.is_empty());
    let rev = rig.open(saved_session, Vec::new());
    let reopened = rig.supervisor.project_states(rev).unwrap();
    assert_eq!(
        reopened,
        [(instrument, SINE.to_string(), sine_state(0.5, 0.0))]
    );
}

/// A conductor with a synth and an effect on track 0, whose
/// banks are published as the supervisor would.
fn conducted() -> (Handle, InsertId, Arc<Parameters>, Arc<Parameters>) {
    let (handle, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let tx = Transaction {
        author: Author::User,
        label: "setup".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TRACK,
                plugin: Some("clap:synth".into()),
            },
            Command::AddInsert {
                strip: StripRef::Track { track: TRACK },
                plugin: "clap:fx".into(),
                at: None,
            },
        ],
    };
    let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
    let done = done.expect("the conductor answers").expect("it applies");
    let Some(Created::Insert(insert)) = done.created.last().copied() else {
        panic!("no insert: {:?}", done.created);
    };
    let param = |id, value| ParamInfo {
        id,
        min: 0.0,
        max: 100.0,
        value,
        automatable: true,
        ..ParamInfo::default()
    };
    let synth = Arc::new(Parameters::new("clap:synth".into(), vec![param(9, 25.0)]));
    let fx = Arc::new(Parameters::new("clap:fx".into(), vec![param(1, 50.0)]));
    let shared = handle.shared();
    shared.publish_controls(std::iter::once((TRACK, synth.clone())));
    shared.publish_insert_controls(std::iter::once((insert, fx.clone())));
    (handle, insert, synth, fx)
}

fn send(handle: &Handle, cmds: Vec<Command>) -> Result<conductor::Done, Refusal> {
    let tx = Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds,
    };
    let done = handle.submit(tx).recv_timeout(Duration::from_secs(5));
    done.expect("the conductor answers")
}

#[test]
fn a_modulated_parameter_keeps_its_knob_in_the_project() {
    let (handle, insert, synth, _) = conducted();
    // Turned by hand to 30 and not saved as an edit yet; 40 on the effect.
    assert!(synth.preview(9, 30.0));
    send(
        &handle,
        vec![Command::SetInsertParam {
            insert,
            id: 1,
            value: 40.0,
        }],
    )
    .unwrap();
    let lfo = Modulator {
        shape: Shape::Triangle,
        period_ticks: 960,
        min: 0.0,
        max: 100.0,
    };
    let modulate = |insert, id| Command::SetModulator {
        track: TRACK,
        target: ModTarget::Param { insert, id },
        modulator: Some(lfo),
    };
    send(&handle, vec![modulate(None, 9), modulate(Some(insert), 1)]).unwrap();

    let view = handle.view();
    let project = &view.session.project;
    let synth_params = &project
        .track(TRACK)
        .unwrap()
        .instrument
        .as_ref()
        .unwrap()
        .params;
    assert_eq!(synth_params.get(&9), Some(&30.0));
    let (_, _, fx) = project.insert(insert).unwrap();
    let undone = handle.undo().recv_timeout(Duration::from_secs(5));
    assert!(undone.unwrap().is_some());
    let view = handle.view();
    let instrument = view
        .session
        .project
        .track(TRACK)
        .unwrap()
        .instrument
        .clone();
    assert_eq!(
        instrument.unwrap().params.get(&9),
        Some(&30.0),
        "undone, the knob stays where it is"
    );
    assert_eq!(
        fx.params.get(&1),
        Some(&40.0),
        "a knob in the project stays"
    );
}
