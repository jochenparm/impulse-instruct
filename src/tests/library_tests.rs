//! The window's browser: the library's sounds with who kept them and when,
//! a sound put onto a track as the user, and the shared plugin rescan.

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::engine_tests::{SINE, fixtures, sine_entry, sine_rig, sine_state};
use crate::agent::sounds::{Sound, Sounds};
use crate::command::{At, Author, Command, Created, Session, Transaction, apply_tx};
use crate::conductor::REPLACED;
use crate::engine::registry::{Registry, Rescan, Scanning};
use crate::engine::supervisor::{Preset, SlotKey};
use crate::library;
use crate::model::TrackId;

/// The test instrument's gain parameter.
const GAIN: u32 = 1;

/// A folder of its own for one test's files.
fn home(test: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "km-library-test-{}-{test}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn quiet_sine(author: &str) -> Sound {
    Sound {
        name: "Quiet sine".into(),
        plugin: SINE.into(),
        role: "lead".into(),
        tags: vec!["soft".into()],
        author: author.into(),
    }
}

#[test]
fn the_browser_lists_who_kept_a_sound_and_when_and_presets_without() {
    let home = home("list");
    let sounds = Sounds::at(&home);
    let kept = sounds.save(&quiet_sine("Bassist"), b"patch").unwrap();
    let presets = [Preset {
        id: "factory/Loud".into(),
        name: "Loud".into(),
        category: None,
    }];
    assert_eq!(sounds.index(SINE, &presets), Ok(true));

    let listed = library::sounds(&home);
    let rows: Vec<_> = listed
        .iter()
        .map(|l| {
            (
                l.sound.name.as_str(),
                l.sound.author.as_str(),
                l.kept.is_some(),
            )
        })
        .collect();
    assert_eq!(rows, [("Quiet sine", "Bassist", true), ("Loud", "", false)]);
    assert_eq!(listed[0].id, kept);
    std::fs::remove_dir_all(home).unwrap();
}

/// The test instrument through a real helper: a kept sound replaces a value
/// set by hand, in one step that undo takes back.  Skipped when the helper
/// is not built.
#[test]
fn a_sound_goes_onto_its_track_afresh_in_one_step_the_user_can_undo() {
    let Some(mut rig) = sine_rig() else { return };
    let track = TrackId(0);
    let slot = SlotKey::Instrument { track };
    // Hold the callback while the old instrument's plans accumulate. A load
    // cannot count on its replacement bank being in the very next block.
    for i in 0..crate::engine::plan_rings().0.plans.slots() {
        rig.submit(vec![Command::SetMix {
            track,
            gain: Some(if i % 2 == 0 { 0.6 } else { 0.7 }),
            pan: None,
            mute: None,
            solo: None,
        }]);
        rig.supervisor.slot_state(slot).unwrap(); // publishes the mix plan
    }
    rig.submit(vec![Command::SetParam {
        track,
        plugin: SINE.into(),
        id: GAIN,
        value: 0.9,
    }]);
    rig.supervisor.slot_state(slot).unwrap();
    let bank = rig.handle.shared().controls(track, SINE).unwrap();
    assert_eq!(bank.current(GAIN), Some(0.9));
    let home = home("load");
    let quiet = sine_state(0.25, 0.0);
    let id = Sounds::at(&home).save(&quiet_sine("you"), &quiet).unwrap();

    let shown = rig.handle.view().epoch();
    let job = library::load(&rig.handle, Some(&rig.supervisor), &home, shown, track, &id);
    // The engine keeps taking plans, as the audio device would.
    let deadline = Instant::now() + Duration::from_secs(30);
    let outcome = loop {
        if let Some(outcome) = job.wait(Duration::from_millis(10)) {
            break outcome;
        }
        assert!(Instant::now() < deadline, "the load did not end");
        rig.run(1);
    };
    assert_eq!(outcome, Ok(()));
    rig.run(1);
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet);
    let view = rig.handle.view();
    let params = |view: &crate::conductor::View| {
        let instrument = view.session.project.track(track)?.instrument.clone()?;
        Some((instrument.plugin, instrument.params))
    };
    assert_eq!(params(&view), Some((SINE.into(), Default::default())));
    assert_eq!(view.undo.as_deref(), Some("Load Quiet sine"));

    let undone = rig.handle.undo().recv_timeout(Duration::from_secs(5));
    assert_eq!(undone.unwrap().as_deref(), Some("Load Quiet sine"));
    let hand_set = params(&rig.handle.view()).unwrap().1;
    assert_eq!(hand_set.get(&GAIN), Some(&0.9));
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.supervisor.slot_state(slot).unwrap() != sine_state(0.9, 0.0) {
        assert!(
            Instant::now() < deadline,
            "undo did not reach the instrument"
        );
        rig.run(1);
    }
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_delayed_load_cannot_assign_a_sound_to_a_recycled_track() {
    let Some(rig) = sine_rig() else { return };
    let add = || {
        rig.submit(vec![Command::AddTrack {
            name: "Second".into(),
            role: None,
        }])
    };
    let [Created::Track(track)] = add().created[..] else {
        panic!("no second track")
    };
    let shown = rig.handle.view();
    let target = library::Destination::new(shown.session.project.track(track).unwrap());
    let home = home("new-track");
    let id = Sounds::at(&home)
        .save(&quiet_sine("you"), &sine_state(0.25, 0.0))
        .unwrap();
    // The chosen file may still be loading when the user replaces the track.
    rig.handle
        .undo()
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(add().created, [Created::Track(track)]);
    let before = rig.handle.view();
    let job = target.load(
        &rig.handle,
        Some(&rig.supervisor),
        &home,
        shown.epoch(),
        &id,
    );
    let error = job.wait(Duration::from_secs(10)).unwrap().unwrap_err();
    assert!(error.contains("destination track changed"), "{error}");
    let after = rig.handle.view();
    assert_eq!(before.session.project.rev, after.session.project.rev);
    assert_eq!(before.history_cursor, after.history_cursor);
    assert!(after.session.project.instrument(track).is_none());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_sound_and_a_preset_belong_only_to_the_instrument_in_the_installation_receipt() {
    use crate::agent::sounds::Source;
    let Some(rig) = sine_rig() else { return };
    let track = TrackId(0);
    let slot = SlotKey::Instrument { track };
    let epoch = rig.handle.view().epoch();
    let quiet = rig
        .supervisor
        .slot_presets(slot)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "Quiet")
        .unwrap();
    let install = || {
        rig.submit(vec![
            Command::SetInstrument {
                track,
                plugin: None,
            },
            Command::SetInstrument {
                track,
                plugin: Some(SINE.into()),
            },
        ])
    };
    let original = install();
    let initial = sine_state(0.5, 0.0);
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), initial);
    let replacement = install();
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), initial);
    assert_ne!(
        original.installed_instruments[&track],
        replacement.installed_instruments[&track]
    );
    let quiet_state = sine_state(0.25, 0.0);
    let before = rig.handle.view();
    for change in [
        Source::State(quiet_state.clone()),
        Source::Preset(quiet.id.clone()),
    ] {
        let rejected = library::apply_sound(&rig.supervisor, epoch, track, SINE, &original, change);
        assert!(rejected.is_err(), "{rejected:?}");
        assert_eq!(rig.supervisor.slot_state(slot).unwrap(), initial);
        assert_eq!(
            rig.handle.view().session.project.rev,
            before.session.project.rev
        );
        assert_eq!(rig.handle.view().history_cursor, before.history_cursor);
    }
    rig.submit(vec![Command::SetTempo { bpm: 99.0 }]);
    library::apply_sound(
        &rig.supervisor,
        epoch,
        track,
        SINE,
        &replacement,
        Source::Preset(quiet.id),
    )
    .unwrap();
    assert_eq!(rig.supervisor.slot_state(slot).unwrap(), quiet_state);
}

#[test]
fn a_sound_load_returns_the_history_decision_for_the_exact_applied_sound() {
    let Some(rig) = sine_rig() else { return };
    let track = TrackId(0);
    let slot = SlotKey::Instrument { track };
    let preset = rig
        .supervisor
        .slot_presets(slot)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "Quiet")
        .unwrap();
    rig.submit(vec![Command::SetTempo { bpm: 131.0 }]);
    let source = rig.handle.view();
    let epoch = Some(source.epoch());
    let (send, received) = mpsc::channel();
    rig.supervisor
        .on_sound_change(std::sync::Arc::new(move |event, cursor| {
            if let Some(cursor) = cursor {
                send.send((event, cursor)).unwrap();
                return Err("load declined by history".into());
            }
            Ok(())
        }));
    let result = rig
        .supervisor
        .load_preset_for(track, SINE, &preset.id, epoch);
    assert_eq!(result, Err("load declined by history".into()));
    let (event, cursor) = received.try_recv().unwrap();
    assert_eq!(cursor, source.cursor_revision);
    assert_eq!(event.epoch, source.epoch());
    assert_eq!(event.revision, source.session.project.rev);
    assert_eq!(event.slot, slot);
    assert_eq!(event.bytes, Some(sine_state(0.25, 0.0)));
}

#[test]
fn a_sound_change_waits_only_for_controls_on_its_own_instrument() {
    let Some(mut rig) = sine_rig() else { return };
    let first = TrackId(0);
    let added = rig.submit(vec![Command::AddTrack {
        name: "Second".into(),
        role: None,
    }]);
    let [Created::Track(second)] = added.created[..] else {
        panic!("no second track");
    };
    rig.submit(vec![Command::SetInstrument {
        track: second,
        plugin: Some(SINE.into()),
    }]);
    crate::agent::wait_for_instrument(&rig.handle, second, SINE, Duration::from_secs(5)).unwrap();
    rig.run(1);
    rig.submit(vec![Command::SetParam {
        track: second,
        plugin: SINE.into(),
        id: GAIN,
        value: 0.9,
    }]);
    // Withhold the callback: only the second helper has a queued override.
    let quiet = sine_state(0.25, 0.0);
    rig.supervisor.set_state(first, quiet.clone()).unwrap();
    assert_eq!(rig.supervisor.state(first).unwrap(), quiet);
    let before = rig.supervisor.state(second).unwrap();
    let refusal = rig.supervisor.set_state(second, quiet).unwrap_err();
    assert!(refusal.contains("pending plugin parameter"), "{refusal}");
    assert_eq!(rig.supervisor.state(second).unwrap(), before);
}

#[test]
fn a_sound_that_is_not_in_the_library_is_refused() {
    let Some(rig) = sine_rig() else { return };
    let job = library::load(
        &rig.handle,
        Some(&rig.supervisor),
        &home("unknown"),
        rig.handle.view().epoch(),
        TrackId(0),
        "no-such-sound",
    );
    let outcome = job.wait(Duration::from_secs(10)).expect("the load ends");
    assert_eq!(outcome, Err("there is no sound no-such-sound".into()));
    assert_eq!(rig.handle.view().undo.as_deref(), Some("test"));
}

/// The user chose a sound for track 0, and another project, whose track 0
/// has no instrument, opened before the load was carried out.
#[test]
fn a_sound_chosen_in_a_project_that_was_replaced_goes_nowhere() {
    let Some(rig) = sine_rig() else { return };
    let home = home("replaced");
    let id = Sounds::at(&home)
        .save(&quiet_sine("you"), &sine_state(0.25, 0.0))
        .unwrap();
    let shown = rig.handle.view().epoch();
    let empty_track = Transaction {
        author: Author::User,
        label: "Add track".into(),
        at: At::Now,
        cmds: vec![Command::AddTrack {
            name: "Other".into(),
            role: None,
        }],
    };
    let other = apply_tx(Session::default(), &empty_track, 0)
        .unwrap()
        .session;
    let opened = rig
        .handle
        .open(other, Vec::new(), Author::User, "Open other");
    opened.recv_timeout(Duration::from_secs(5)).unwrap();

    let track = TrackId(0);
    let job = library::load(&rig.handle, Some(&rig.supervisor), &home, shown, track, &id);
    let outcome = job.wait(Duration::from_secs(10)).expect("the load ends");
    assert_eq!(outcome, Err(REPLACED.into()));
    let view = rig.handle.view();
    let other_track = view.session.project.track(track).unwrap();
    assert_eq!(other_track.name, "Other");
    assert!(
        other_track.instrument.is_none(),
        "{:?}",
        other_track.instrument
    );
    assert_eq!(view.undo.as_deref(), None);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn one_rescan_runs_at_a_time_and_a_failed_one_still_ends() {
    let (rescan, registry) = (Rescan::default(), Registry::default());
    let (started, scanning) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let first = {
        let (rescan, registry) = (rescan.clone(), registry.clone());
        std::thread::spawn(move || {
            rescan.run(&registry, || {
                started.send(()).unwrap();
                released.recv().unwrap();
                Ok(vec![sine_entry(PathBuf::from("sine.clap"))])
            })
        })
    };
    scanning.recv().unwrap();
    assert!(rescan.status().running);
    // The window cannot start another meanwhile.
    let helper = PathBuf::from("/nonexistent/km-host");
    assert!(!rescan.start(registry.clone(), helper, home("rescan")));
    release.send(()).unwrap();
    assert_eq!(first.join().unwrap(), Ok(1));
    let done = Scanning {
        running: false,
        last: Some(Ok(1)),
    };
    assert_eq!(rescan.status(), done);

    let crashed = std::panic::catch_unwind(AssertUnwindSafe(|| {
        rescan.run(&registry, || panic!("the scanner crashed"))
    }));
    assert!(crashed.is_err());
    let failed = Scanning {
        running: false,
        last: Some(Err("the scan failed".into())),
    };
    assert_eq!(rescan.status(), failed);
    assert_eq!(registry.list().len(), 1, "a failed scan keeps the plugins");
}

#[test]
fn the_waveform_shows_where_a_phrase_is_loud_however_short() {
    let decaying = [[0.8, -0.2], [0.1, -0.6], [0.3, 0.0], [0.0, 0.1]];
    assert_eq!(library::waveform(&decaying, 2), [0.8, 0.3]);
    assert_eq!(library::waveform(&decaying[..1], 3), [0.8, 0.8, 0.8]);
    assert_eq!(library::waveform(&[], 2), [0.0, 0.0]);
}

#[test]
fn plugin_auditions_play_a_private_phrase_through_the_chosen_chain() {
    use super::engine_tests::{DELAY, OCTAVE, delay_entry, octave_entry};
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![
        sine_entry(plugin.clone()),
        octave_entry(plugin.clone()),
        delay_entry(plugin),
    ]);
    let audition = |key, instrument| {
        library::preview_plugin(&registry, &helper, key, instrument, 48_000)
            .wait(Duration::from_secs(60))
            .expect("preview completed")
    };
    assert!(audition(DELAY, None).unwrap_err().contains("instrument"));
    // The first note is C3 for 0.875 seconds. Count its positive crossings
    // over the first 0.75 s to distinguish a real MIDI effect from a dry preview.
    for (key, source, hz) in [
        (SINE, None, 130.81),
        (DELAY, Some(SINE), 130.81),
        (OCTAVE, Some(SINE), 261.63),
    ] {
        let preview = audition(key, source).unwrap();
        assert_eq!(preview.frames.len(), 96_000);
        let crossings = preview.frames[..36_000]
            .windows(2)
            .filter(|pair| pair[0][0] <= 0.0 && pair[1][0] > 0.0)
            .count();
        assert!(
            (crossings as f64 - hz * 0.75).abs() <= 1.0,
            "{key} had {crossings} crossings"
        );
    }
}

/// A kept sound at gain 0.75 and the test instrument's Quiet preset, at
/// 0.25, through the test instrument in a helper of their own: neither
/// sounds like its default gain, 0.5.  The phrase's notes have velocity
/// 100 of 127.  Skipped when the helper is not built.
#[test]
fn a_kept_sound_and_a_preset_preview_through_their_own_patch() {
    let Some(rig) = sine_rig() else { return };
    let (helper, plugin) = fixtures().expect("the helper is built");
    let home = home("preview");
    let sounds = Sounds::at(&home);
    let loud = sounds
        .save(&quiet_sine("you"), &sine_state(0.75, 0.0))
        .unwrap();
    let slot = SlotKey::Instrument { track: TrackId(0) };
    let presets = rig.supervisor.slot_presets(slot).unwrap();
    assert_eq!(sounds.index(SINE, &presets), Ok(true));
    let listed = library::sounds(&home);
    let quiet = listed
        .iter()
        .find(|l| l.sound.name == "Quiet")
        .expect("Quiet");

    let registry = Registry::with(vec![sine_entry(plugin)]);
    for (id, gain) in [(loud.as_str(), 0.75), (quiet.id.as_str(), 0.25)] {
        let job = library::preview(&registry, &helper, &home, id, 48_000);
        let preview = job
            .wait(Duration::from_secs(60))
            .expect("rendered")
            .unwrap();
        let loudest = preview.waveform.iter().copied().fold(0.0f32, f32::max);
        let heard = gain * 100.0 / 127.0;
        assert!(
            (loudest - heard).abs() < 1e-3,
            "{id}: {loudest}, not {heard}"
        );
        assert_eq!(preview.waveform.len(), library::WAVEFORM);
        assert_eq!(preview.frames.len(), 96_000, "two seconds at 48 kHz");
    }
    std::fs::remove_dir_all(home).unwrap();
}
