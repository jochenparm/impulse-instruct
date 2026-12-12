//! Real event-only plugins, each in its own helper process.
use super::*;
use std::sync::atomic::Ordering::Relaxed;

impl Plugin {
    fn octave(self) -> &'static str {
        match self {
            Plugin::Clap => "kapellmeister.test.octave",
            Plugin::Vst3 => "4B4D54455354204F4354415656535433",
            #[cfg(feature = "lv2")]
            Plugin::Lv2 => "urn:kapellmeister:test-transpose",
        }
    }
}

fn exercise(effects: &[Plugin], synth: Plugin) {
    let mut s = Session::start(synth, 128);
    // Keep the instrument at stage zero and link each effect to the
    // preceding stage. Only the last helper produces samples.
    let mut helpers = Vec::new();
    for (i, &plugin) in effects.iter().enumerate() {
        let (mut helper, desc) = plugin.load_id(plugin.octave());
        assert_eq!(desc.name, "KM Test Octave", "{plugin:?}");
        assert!(desc.is_midi_effect && !desc.is_instrument, "{desc:?}");
        let reply = helper.activate(RATE, 128, (i + 1) as u8, None, s.chain_fd.as_fd());
        assert!(
            matches!(reply, Ok(Reply::Activated { .. })),
            "{plugin:?}: {reply:?}"
        );
        // Even before the first mix, an editor control block must run without audio buses.
        let (reply, _) = helper
            .request(Request::ApplyEditorParameters { values: vec![] }, &[])
            .unwrap();
        assert_eq!(reply, Reply::Ok, "{plugin:?}");
        let stage = &s.chain.stages[i + 1];
        stage.next.store(i as u32, Relaxed);
        stage.io.store(((i + 1) % 2) as u32, Relaxed);
        stage.midi_effect.store(1, Relaxed);
        helpers.push(helper);
    }
    let mut cycle = |notes: &[Event], gain: &[Event]| {
        // SAFETY: the previous cycle has completed. Stage zero receives
        // its own parameter changes and no direct notes from the app.
        unsafe {
            for index in 1..effects.len() {
                write_events(&s.chain, index, &[]);
            }
            write_events(&s.chain, effects.len(), notes);
        }
        let [left, right] = s.run_from(effects.len(), gain);
        assert_eq!(left, right);
        left
    };
    let key = 69 - 12 * effects.len() as u32;
    let first = cycle(
        &[event(13, EV_NOTE_ON, key, 1.)],
        &[
            event(13, EV_PARAM, synth.param(0), 0.25),
            event(71, EV_PARAM, synth.param(0), 0.75),
        ],
    );
    let second = cycle(&[event(17, EV_NOTE_OFF, key, 0.)], &[]);
    for (i, &sample) in first.iter().chain(&second).enumerate() {
        let expected = if (13..145).contains(&i) {
            let gain = if i < 71 { 0.25 } else { 0.75 };
            gain * (TAU * 440.0 * (i - 13) as f64 / f64::from(RATE)).cos()
        } else {
            0.
        };
        assert!(
            (f64::from(sample) - expected).abs() < 1e-5,
            "{effects:?} into {synth:?}, sample {i}: {sample}, expected {expected}"
        );
    }
    // An effect that emits nothing has filtered the input. The original
    // note must not leak through, nor can a previous output be replayed.
    let silent = cycle(&[event(3, EV_NOTE_ON, 120, 1.)], &[]);
    assert!(
        silent.iter().all(|&x| x == 0.),
        "{effects:?} into {synth:?}"
    );
    if effects.len() == 1 {
        // Fill both producers. At each sample the transposer must preserve
        // an attack immediately followed by its release on the same key.
        use km_ipc::shm::MAX_EVENTS;
        let pairs = (0..MAX_EVENTS)
            .map(|i| Event {
                kind: if i % 2 == 0 { EV_NOTE_ON } else { EV_NOTE_OFF },
                offset: (i / 8) as u32,
                key: 24 + ((i / 2) % 70) as u8,
                chan: ((i / 2) % 16) as u8,
                value: if i % 2 == 0 { 1. } else { 0. },
                ..Event::default()
            })
            .collect::<Vec<_>>();
        let params = pairs
            .iter()
            .map(|e| event(e.offset, EV_PARAM, synth.param(0), 0.5))
            .collect::<Vec<_>>();
        assert!(cycle(&pairs, &params).iter().all(|v| *v == 0.), "{synth:?}");
        assert!(cycle(&[], &[]).iter().all(|v| *v == 0.), "{synth:?}");
    }

    let press = |time, kind, value| Event {
        chan: 9,
        ..event(time, kind, key, value)
    };
    cycle(
        &[
            press(1, EV_NOTE_ON, 1.),
            press(17, EV_POLY_PRESSURE, 31. / 127.),
            press(19, EV_NOTE_OFF, 0.),
        ],
        &[],
    );
    let stage = &s.chain.stages[0];
    assert_eq!(stage.n_in.load(Relaxed), 3);
    // SAFETY: run_from waited for this cycle. Copy the event before proceeding.
    let pressure = unsafe { (*stage.events_ptr())[1] };
    assert_eq!(
        (pressure.kind, pressure.key, pressure.chan, pressure.offset),
        (EV_POLY_PRESSURE, 69, 9, 17)
    );
    assert!((pressure.value - 31. / 127.).abs() < 1e-6);

    // Keep an extra-channel note sounding at the last effect. The app can
    // switch its upstream path without knowing the note or channel to stop.
    let held = Event {
        chan: 10,
        ..event(1, EV_NOTE_ON, 57, 1.)
    };
    // SAFETY: run_from waited for the previous cycle.
    unsafe { write_events(&s.chain, 1, &[held]) };
    assert!(s.run_from(1, &[])[0].iter().any(|x| x.abs() > 0.1));
    s.chain.stages[1].reset_notes.store(1, Relaxed);
    // SAFETY: the previous cycle is complete.
    unsafe { write_events(&s.chain, 1, &[]) };
    assert!(s.run_from(1, &[])[0].iter().all(|x| *x == 0.0), "{synth:?}");
    let stage = &s.chain.stages[0];
    // SAFETY: the final cycle is complete and the app owns the inputs again.
    let input = unsafe { &*stage.events_ptr() };
    assert!(
        input[..stage.n_in.load(Relaxed) as usize]
            .iter()
            .any(|e| { (e.offset, e.kind, e.chan, e.key) == (0, EV_NOTE_OFF, 10, 69) }),
        "{effects:?} did not release the transposed key"
    );
}

#[test]
fn each_midi_format_reaches_the_instrument_in_the_same_block() {
    for &plugin in ALL {
        exercise(&[plugin], plugin);
    }
}

#[test]
fn effects_in_different_formats_process_each_others_output() {
    #[cfg(feature = "lv2")]
    let synth = Plugin::Lv2;
    #[cfg(not(feature = "lv2"))]
    let synth = Plugin::Clap;
    exercise(&[Plugin::Vst3, Plugin::Clap], synth);
}
