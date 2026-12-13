// The test plugin ships a Quiet preset at gain 0.25.

use super::*;
use crate::engine::supervisor::{PluginTarget, SlotKey};

#[test]
fn a_device_preset_stays_with_its_project_installation_and_helper() {
    let Some(rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let view = rig.handle.view();
    let owner = view.session.project.instrument(TRACK).unwrap().instance();
    let shown = rig.strip();
    let target = PluginTarget::displayed(&shown, view.epoch(), owner.clone()).unwrap();
    let presets = rig.supervisor.presets_at(target.clone()).unwrap();
    let quiet = presets.iter().find(|p| p.name == "Quiet").unwrap();
    let mut restarted = shown.clone();
    restarted.pid = Some(shown.pid.unwrap() + 1);
    let another = crate::model::Instrument::new(SINE.into()).instance();
    for stale in [
        PluginTarget::displayed(&shown, view.epoch() + 1, owner.clone()),
        PluginTarget::displayed(&restarted, view.epoch(), owner),
        PluginTarget::displayed(&shown, view.epoch(), another),
    ] {
        let target = stale.unwrap();
        assert!(rig.supervisor.presets_at(target.clone()).is_err());
        assert!(
            rig.supervisor
                .load_preset_at(target, quiet.id.clone())
                .is_err()
        );
    }
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sine_state(0.5, 0.0));
    rig.supervisor
        .load_preset_at(target, quiet.id.clone())
        .unwrap();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sine_state(0.25, 0.0));
    assert_eq!(rig.strip().pid, shown.pid);
}

#[test]
fn an_inactive_instrument_applies_queued_controls_before_a_preset() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let power = |bypass| Command::BypassInstrument {
        track: TRACK,
        plugin: SINE.into(),
        bypass,
    };
    let quiet = rig
        .supervisor
        .presets_for(TRACK, SINE)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "Quiet")
        .unwrap();
    rig.submit(vec![power(true)]);
    rig.sync();
    rig.submit(vec![Command::SetParam {
        track: TRACK,
        plugin: SINE.into(),
        id: 1,
        value: 0.75,
    }]);
    rig.supervisor
        .slot_load_preset(SlotKey::Instrument { track: TRACK }, &quiet.id)
        .unwrap();
    rig.submit(vec![power(false)]);
    rig.sync();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), sine_state(0.25, 0.0));
}

#[test]
fn a_bypassed_single_vst3_does_not_queue_a_program_for_later() {
    check_bypassed_program("4B4D544553542053494E452056535433");
}

#[test]
fn a_bypassed_split_vst3_does_not_change_either_half() {
    check_bypassed_program("4B4D544553542053494E452053504C54");
}

fn check_bypassed_program(id: &str) {
    let Some((helper, library)) = fixtures() else {
        return;
    };
    let bundle = std::env::current_exe()
        .unwrap()
        .with_extension("bundles")
        .join(format!("{id}.vst3"));
    let dir = bundle
        .join("Contents")
        .join(format!("{}-linux", std::env::consts::ARCH));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{id}.so"));
    let staging = file.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::copy(library, &staging).unwrap();
    std::fs::rename(staging, file).unwrap();

    let mut entry = sine_entry(bundle);
    entry.format = Format::Vst3;
    entry.desc.id = id.into();
    entry.key = registry::key(entry.format, id);
    let plugin = entry.key.clone();
    let mut rig = Rig::with(helper, vec![entry], 128, 50.0, a4_all_bar());
    let power = |bypass| Command::BypassInstrument {
        track: TRACK,
        plugin: plugin.clone(),
        bypass,
    };
    let slot = SlotKey::Instrument { track: TRACK };
    let quiet = rig
        .supervisor
        .slot_presets(slot)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "Quiet")
        .unwrap();
    let before = rig.supervisor.state(TRACK).unwrap();
    rig.submit(vec![power(true)]);
    rig.sync();
    let listed = rig.supervisor.slot_presets(slot);
    let loaded = rig.supervisor.slot_load_preset(slot, &quiet.id);
    let saved = rig.supervisor.state(TRACK).unwrap();
    rig.submit(vec![power(false)]);
    rig.sync();
    let gain = peak(&rig.play(8));
    assert_eq!(saved, before, "{plugin} changed while off: {loaded:?}");
    assert!((gain - 0.5).abs() < 1e-3, "{plugin} resumed at {gain}");
    assert!(loaded.unwrap_err().contains("Turn on"));
    assert!(listed.unwrap_err().contains("Turn on"));
    assert!(rig.supervisor.slot_presets(slot).is_ok());
}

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

#[test]
fn a_call_for_a_plugin_the_track_no_longer_plays_is_refused() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let quiet = rig.supervisor.presets_for(TRACK, SINE).unwrap();
    let quiet = quiet.into_iter().find(|p| p.name == "Quiet").unwrap();
    let before = rig.supervisor.state_for(TRACK, SINE).unwrap();
    for refused in [
        rig.supervisor.state_for(TRACK, DELAY).err(),
        rig.supervisor.presets_for(TRACK, DELAY).err(),
        rig.supervisor
            .load_preset_for(TRACK, DELAY, &quiet.id, None)
            .err(),
        rig.supervisor
            .set_state_for(TRACK, DELAY, before.clone(), None)
            .err(),
    ] {
        let why = refused.expect("refused");
        assert!(why.contains(SINE) && why.contains(DELAY), "{why}");
    }
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), before);

    rig.supervisor
        .load_preset_for(TRACK, SINE, &quiet.id, None)
        .unwrap();
    let quiet_state = sine_state(0.25, 0.0);
    assert_eq!(rig.supervisor.state_for(TRACK, SINE).unwrap(), quiet_state);
    rig.supervisor
        .set_state_for(TRACK, SINE, before.clone(), None)
        .unwrap();
    assert_eq!(rig.supervisor.state(TRACK).unwrap(), before);

    // Another plugin takes the track: calls meant for the sine fail.
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: Some(DELAY.into()),
    }]);
    rig.wait_for("the new instrument", |s| {
        s.iter()
            .any(|i| i.plugin == DELAY && i.state == SlotState::Running)
    });
    assert!(rig.supervisor.state_for(TRACK, SINE).is_err());
    assert!(
        rig.supervisor
            .load_preset_for(TRACK, SINE, &quiet.id, None)
            .is_err()
    );
}
