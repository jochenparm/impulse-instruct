// Project files, the engine's side: every plugin state of a project out of
// the supervisor for saving, and into it when a project is opened.

use super::*;
use crate::command::Created;
use crate::engine::supervisor::SlotKey;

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
