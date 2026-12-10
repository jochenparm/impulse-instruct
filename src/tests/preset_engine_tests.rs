// A plugin's own presets through the supervisor, against the test
// plugin's CLAP face, which ships one: Quiet, at gain 0.25.

use super::*;
use crate::engine::supervisor::SlotKey;

#[test]
fn a_preset_loads_by_its_id_and_its_sound_becomes_the_state() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let presets = rig.supervisor.slot_presets(slot).unwrap();
    let quiet = presets.iter().find(|p| p.name == "Quiet");
    let quiet = quiet.unwrap_or_else(|| panic!("no Quiet in {presets:?}"));
    assert_eq!(quiet.category.as_deref(), Some("lead"));

    rig.supervisor.slot_load_preset(slot, &quiet.id).unwrap();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sine_state(0.25, 0.0));
    let gain = rig.supervisor.params(TRACK).unwrap();
    assert_eq!(gain[0].value, 0.25);
    let bar = rig.play(BAR / 128);
    assert!((peak(&bar) - 0.25).abs() < 1e-3, "peak {}", peak(&bar));

    let unknown = rig.supervisor.slot_load_preset(slot, "no such preset");
    assert!(unknown.is_err(), "{unknown:?}");
    // The id outlives the helper: another one loads it unlisted.
    let Some(other) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    other.supervisor.slot_load_preset(slot, &quiet.id).unwrap();
    assert_eq!(
        other.supervisor.state(TRACK).unwrap(),
        sine_state(0.25, 0.0)
    );
}
