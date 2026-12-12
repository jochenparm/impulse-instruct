//! A MIDI effect, instrument and audio effect running as distinct helpers.
use super::*;
use crate::command::{Created, Refusal};

fn add_midi(plugin: &str) -> Command {
    Command::AddMidiEffect {
        track: TRACK,
        plugin: plugin.into(),
        at: None,
    }
}

fn audio(plugin: &str) -> Command {
    Command::AddInsert {
        strip: on_track(0),
        plugin: plugin.into(),
        at: None,
    }
}

#[test]
fn mismatched_plugin_roles_refuse_the_whole_transaction() {
    let registry = Registry::with(vec![
        octave_entry(PathBuf::new()),
        delay_entry(PathBuf::new()),
    ]);
    let (handle, _ports, _) = conductor::spawn_with_registry(Session::default(), registry);
    for bad in [
        audio(OCTAVE),
        add_midi(DELAY),
        Command::SetInstrument {
            track: TRACK,
            plugin: Some(OCTAVE.into()),
        },
    ] {
        let response = handle
            .submit(Transaction {
                author: Author::User,
                label: "insert".into(),
                at: At::Now,
                cmds: vec![
                    Command::AddTrack {
                        name: "Keys".into(),
                        role: None,
                    },
                    bad,
                ],
            })
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert!(matches!(response, Err(Refusal::Invalid(_))), "{response:?}");
        assert!(handle.view().session.project.tracks.is_empty());
    }
}

fn with_octave(notes: Vec<NoteSpec>) -> Option<Rig> {
    let (helper, plugin) = fixtures()?;
    let entries = vec![
        sine_entry(plugin.clone()),
        octave_entry(plugin.clone()),
        delay_entry(plugin),
    ];
    Some(Rig::with(helper, entries, 128, 50.0, notes))
}

fn assert_tone(samples: &[f32], start: usize, hz: f64, gain: f64) {
    assert_eq!(samples.iter().position(|v| *v != 0.), Some(start));
    for (n, &sample) in samples[start..start + 400].iter().enumerate() {
        let expected = gain * (std::f64::consts::TAU * hz * n as f64 / f64::from(RATE)).cos();
        assert!(
            (f64::from(sample) - expected).abs() < 1e-4,
            "{hz} Hz, sample {n}: {sample} vs {expected}"
        );
    }
}

#[test]
fn an_audio_feed_skips_dormant_midi_effects_and_keeps_their_project_slots() {
    let Some(mut rig) = with_octave(Vec::new()) else {
        return;
    };
    let done = rig.submit(vec![Command::AddTrack {
        name: "Voice".into(),
        role: None,
    }]);
    let [Created::Track(track)] = done.created[..] else {
        panic!("no voice")
    };
    let done = rig.submit(vec![
        Command::AddMidiEffect {
            track,
            plugin: OCTAVE.into(),
            at: None,
        },
        Command::AddInsert {
            strip: StripRef::Track { track },
            plugin: DELAY.into(),
            at: None,
        },
    ]);
    let [Created::Insert(midi), Created::Insert(audio)] = done.created[..] else {
        panic!("no inserts")
    };
    let midi = supervisor::SlotKey::Insert { insert: midi };
    let audio = supervisor::SlotKey::Insert { insert: audio };
    let mut input = rig.supervisor.pcm_input(track).unwrap();
    rig.wait_for("the audio effect alone", |slots| {
        slots
            .iter()
            .any(|s| s.slot == audio && s.state == SlotState::Running)
            && slots.iter().all(|s| s.slot != midi)
    });
    rig.sync();
    let view = rig.handle.view();
    let saved = supervisor::all_slots(&view.session.project);
    assert!(saved.contains_key(&midi) && saved.contains_key(&audio));
    assert_eq!(input.push(&[0.25; 128], RATE), 128);
    let heard = rig.run(3);
    let at = LIMITER_DELAY + 100 + 2;
    assert!(heard[..at].iter().all(|s| *s == 0.));
    assert_eq!(heard[at], 0.25);
}

#[test]
fn generated_notes_reach_the_instrument_before_the_audio_inserts() {
    let Some(mut rig) = with_octave(a4_on_the_second_sixteenth()) else {
        return;
    };
    let done = rig.submit(vec![audio(DELAY), add_midi(OCTAVE)]);
    let [Created::Insert(delay), Created::Insert(midi)] = done.created[..] else {
        panic!("missing inserts")
    };
    rig.wait_for("all three helpers", |slots| {
        slots.len() == 3 && slots.iter().all(|slot| slot.state == SlotState::Running)
    });
    rig.submit(vec![Command::SetInsertParam {
        insert: delay,
        id: 1,
        value: 0.5,
    }]);
    rig.sync();
    let start = 240 * SAMPLES_PER_TICK + LIMITER_DELAY + 100;
    assert_tone(&rig.play(80), start, 880., 0.25);
    rig.submit(vec![Command::BypassInsert {
        insert: midi,
        bypass: true,
    }]);
    rig.sync();
    assert_tone(&rig.bar(1), start, 440., 0.25);
    rig.handle
        .undo()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    rig.sync();
    assert_tone(&rig.bar(3), start, 880., 0.25);
}

#[test]
fn bypassing_a_midi_effect_releases_a_held_transposed_note() {
    let Some(mut rig) = with_octave(a4_all_bar()) else {
        return;
    };
    let done = rig.submit(vec![add_midi(OCTAVE)]);
    let [Created::Insert(insert)] = done.created[..] else {
        panic!("missing MIDI effect")
    };
    rig.wait_for("both helpers", |slots| {
        slots.len() == 2 && slots.iter().all(|slot| slot.state == SlotState::Running)
    });
    rig.sync();
    let first = rig.play(8);
    assert!(peak(&first) > 0.4);
    rig.submit(vec![Command::BypassInsert {
        insert,
        bypass: true,
    }]);
    rig.sync();
    let after = rig.run(2);
    assert!(
        peak(&after) < 1e-5,
        "old notes survived the MIDI path change"
    );
}
