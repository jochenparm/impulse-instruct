// Parallel plugin chains: every track's chain starts before the callback
// waits for any, then every bus's, each strip's helpers on a core of their
// own; the mix is the one the chains make one after another.

use super::*;
use crate::command::Created;
use crate::engine::device::pick_chain_cores;
use crate::engine::supervisor::least_used_core;

/// Two sines, both sending to a bus through the test delay, for a bar.
fn mixed(parallel: bool) -> Option<Vec<f32>> {
    let (helper, plugin) = fixtures()?;
    let entries = vec![sine_entry(plugin.clone()), delay_entry(plugin)];
    let mut rig = Rig::make(helper, entries, 128, 50.0, a4_all_bar(), parallel, None);
    let done = rig.submit(vec![
        Command::AddTrack {
            name: "Low".into(),
            role: None,
        },
        Command::AddBus {
            name: "Echo".into(),
        },
    ]);
    let [Created::Track(low), Created::Bus(bus)] = done.created[..] else {
        panic!("{:?}", done.created);
    };
    let a3 = NoteSpec {
        pitch: 57,
        ..a4_all_bar()[0]
    };
    rig.submit(vec![
        Command::SetInstrument {
            track: low,
            plugin: Some(SINE.into()),
        },
        Command::AddClip {
            track: low,
            name: None,
            bars: Some(1),
            notes: Some(vec![a3]),
            launch: Some(true),
        },
        Command::SetSend {
            track: TRACK,
            bus,
            level: Some(0.5),
        },
        Command::SetSend {
            track: low,
            bus,
            level: Some(0.25),
        },
        Command::AddInsert {
            strip: StripRef::Bus { bus },
            plugin: DELAY.into(),
            at: None,
        },
    ]);
    rig.wait_for("both sines and the delay to run", |s| {
        s.iter().filter(|i| i.state == SlotState::Running).count() == 3
    });
    rig.sync();
    Some(rig.play(BAR / 128))
}

#[test]
fn parallel_chains_mix_what_chains_one_after_another_do() {
    let Some(serial) = mixed(false) else {
        return;
    };
    let parallel = mixed(true).expect("the helper ran once");
    assert!(peak(&serial) > 0.5, "peak {}", peak(&serial));
    assert_eq!(serial, parallel);
}

#[test]
fn parallel_chains_use_the_fast_cores_the_engines_first() {
    let performance: Vec<usize> = (0..16).collect();
    let allowed: Vec<usize> = (0..28).collect();
    let mut expected = vec![5];
    expected.extend((2..16).filter(|&c| c != 5));
    assert_eq!(
        pick_chain_cores(&allowed, Some(&performance), Some(5)),
        expected
    );
    // Cores 0 and 1 only when there are no others.
    assert_eq!(pick_chain_cores(&[0, 1, 2, 3], None, None), [2, 3]);
    assert_eq!(pick_chain_cores(&[0, 1], None, Some(1)), [1, 0]);
    // Fast cores this process may not use do not count.
    assert_eq!(
        pick_chain_cores(&[20, 21], Some(&performance), None),
        [20, 21]
    );
}

#[test]
fn a_new_strip_goes_to_the_core_fewest_strips_use() {
    assert_eq!(least_used_core(&[], [].into_iter()), None);
    assert_eq!(least_used_core(&[4, 2, 3], [].into_iter()), Some(4));
    assert_eq!(least_used_core(&[4, 2, 3], [4, 2, 4].into_iter()), Some(3));
    assert_eq!(
        least_used_core(&[4, 2, 3], [4, 2, 3, 9].into_iter()),
        Some(4)
    );
}

#[test]
fn parallel_chains_fall_back_to_one_core_and_say_why() {
    use crate::engine::device::{Chains, chains_for};
    let off = |why: &str| Chains {
        cores: Vec::new(),
        refused: Some(why.into()),
    };
    assert_eq!(chains_for(false, Ok(()), vec![2, 3]), Chains::default());
    assert_eq!(
        chains_for(true, Err("no write access".into()), vec![2, 3]),
        off("no write access")
    );
    assert_eq!(
        chains_for(true, Ok(()), vec![2]),
        off("fewer than two selected cores are available")
    );
    assert_eq!(
        chains_for(true, Ok(()), vec![2, 3]),
        Chains {
            cores: vec![2, 3],
            refused: None
        }
    );
}
