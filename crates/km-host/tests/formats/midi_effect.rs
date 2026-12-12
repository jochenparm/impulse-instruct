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
