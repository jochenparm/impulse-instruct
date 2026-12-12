//! The same emitted notes and control samples drive plugin and MIDI destinations.
use super::{n, snap};
use crate::model::modulation::{Envelope, Shape};
use crate::model::{ModTarget, Modulation, Modulator, TrackId};
use crate::sequencer::render::{
    EventKind, Events, OutEvent, PlaybackSnapshot, RenderState, render_block, render_with_live,
};

fn lanes(snap: &mut PlaybackSnapshot, shape: Shape) {
    for target in [
        ModTarget::Param {
            insert: None,
            id: 7,
        },
        ModTarget::Cc { controller: 74 },
    ] {
        snap.modulators.push(Modulation {
            track: TrackId(0),
            target,
            modulator: Modulator {
                shape,
                period_ticks: 3,
                min: 0.0,
                max: 100.0,
                steps: vec![0.1, 0.8, 0.4],
                seed: 625,
                envelope: Envelope {
                    attack_ticks: 4,
                    decay_ticks: 4,
                    sustain: 0.6,
                    release_ticks: 8,
                },
            },
        });
    }
}

fn controls(snap: &PlaybackSnapshot, block: u32, total: u32, start: f64) -> Vec<(f64, u8)> {
    let mut state = RenderState::default();
    state.play_from(start);
    let mut out = Events::with_capacity(256);
    let mut heard = Vec::new();
    let mut param = None;
    let mut cc = None;
    let mut at = 0;
    while at < total {
        let n = block.min(total - at);
        render_block(snap, None, &mut state, n, 1920.0, &mut out);
        assert_eq!(out.dropped, 0);
        let mut events = out.as_slice().iter().peekable();
        for f in 0..n {
            while let Some(e) = events.next_if(|e| e.frame == f) {
                match e.kind {
                    EventKind::ModParam { value, .. } => param = value,
                    EventKind::ModCc { value, .. } => cc = value,
                    _ => {}
                }
            }
            let v = param.unwrap();
            assert_eq!(cc, Some(v.round() as u8));
            heard.push((v, cc.unwrap()));
        }
        at += n;
    }
    heard
}

#[test]
fn held_steps_and_random_change_on_period_boundaries_and_seek_exactly() {
    for shape in [Shape::Step, Shape::Random] {
        let mut s = snap(120.0, 0.0, 100, vec![]);
        lanes(&mut s, shape);
        for block in [1, 5, 16, 63] {
            for (i, (v, _)) in controls(&s, block, 50, 5.0).into_iter().enumerate() {
                assert_eq!(v, s.modulators[0].modulator.value_at(5.0 + i as f64));
            }
        }
    }
}

#[test]
fn envelope_follows_the_notes_that_sounded_including_retriggers_and_the_last_release() {
    let mut missed = n(3, 3, 10, 57);
    missed.prob = 0.0;
    let mut s = snap(
        120.0,
        0.0,
        128,
        vec![missed, n(8, 8, 19, 60), n(16, 16, 24, 64)],
    );
    lanes(&mut s, Shape::Envelope);
    let reference = controls(&s, 1, 55, 0.);
    for block in [7, 11, 24, 64] {
        assert_eq!(controls(&s, block, 55, 0.), reference);
    }
    for (tick, v) in [
        (7, 0),
        (8, 0),
        (12, 100),
        (16, 0),
        (20, 100),
        (24, 60),
        (27, 60),
        (40, 60),
        (44, 30),
        (48, 0),
    ] {
        assert_eq!(reference[tick].1, v, "tick {tick}");
    }
    // A seek into the middle of a note doesn't synthesize an onset.
    assert!(controls(&s, 11, 6, 30.).iter().all(|&(v, _)| v == 0.));
}

#[test]
fn routed_live_notes_use_their_own_track_and_epoch_even_when_stopped() {
    let mut s = snap(120.0, 0.0, 128, vec![]);
    s.epoch = 42;
    lanes(&mut s, Shape::Envelope);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(64);
    let on = EventKind::NoteOn {
        pitch: 60,
        vel: 100,
    };
    let off = EventKind::NoteOff { pitch: 60 };
    let mut run = |notes: &[(u64, u32, EventKind)], n: u32| {
        let live = notes.iter().map(|&(epoch, id, kind)| {
            (
                epoch,
                OutEvent {
                    frame: 0,
                    track: TrackId(id),
                    kind,
                },
            )
        });
        render_with_live(&s, None, &mut state, n, 1920.0, &mut out, live);
        out.as_slice()
            .iter()
            .filter_map(|e| {
                if let EventKind::ModCc { value: Some(v), .. } = e.kind {
                    Some(v)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    };
    assert!(run(&[(41, 0, on), (42, 1, on)], 4).is_empty());
    assert_eq!(run(&[(42, 0, on)], 8), [0, 100]);
    assert_eq!(run(&[(42, 0, on)], 8), [0, 100]);
    assert_eq!(run(&[(42, 0, off)], 8), [60]);
    assert_eq!(run(&[(42, 0, off)], 12), [60, 30, 0]);
}

#[test]
fn dense_step_events_leave_space_for_later_note_offs_and_plugin_restores() {
    let mut s = snap(120., 0., 128, vec![n(0, 0, 40, 60)]);
    lanes(&mut s, Shape::Step);
    for m in &mut s.modulators {
        m.modulator.period_ticks = 1;
    }
    let mut new = s.clone();
    new.switch_at = Some(20);
    new.modulators.clear();
    let mut state = RenderState::default();
    state.play_from(0.);
    let mut out = Events::with_capacity(8);
    render_block(&s, Some(&new), &mut state, 64, 1920., &mut out);
    assert!(out.dropped > 0);
    for (frame, kind) in [
        (
            0,
            EventKind::NoteOn {
                pitch: 60,
                vel: 100,
            },
        ),
        (
            20,
            EventKind::ModParam {
                insert: None,
                id: 7,
                value: None,
            },
        ),
        (
            20,
            EventKind::ModCc {
                controller: 74,
                value: None,
            },
        ),
        (40, EventKind::NoteOff { pitch: 60 }),
    ] {
        assert!(
            out.as_slice()
                .iter()
                .any(|e| e.frame == frame && e.kind == kind),
            "{frame}: {kind:?}, {:?}",
            out.as_slice()
        );
    }
}

#[test]
fn the_placement_gates_the_envelope_at_each_loop_and_its_trim_releases_it() {
    use crate::command::{Author, Session, apply};
    use crate::sequencer::render::compile_playback;
    use serde_json::json;
    let mut session = Session::default();
    for cmd in [
        json!({"cmd":"add_track","name":"Placed"}),
        json!({"cmd":"add_clip","track":0,"bars":1,"notes":[{"start":0,"len":100,"pitch":42}]}),
        json!({"cmd":"place_clip","clip":1,"start":10,"len":20}),
        json!({"cmd":"set_loop_region","region":{"start":10,"end":50}}),
        json!({"cmd":"play"}),
    ] {
        session = apply(
            session,
            &serde_json::from_value(cmd).unwrap(),
            &Author::User,
            0,
        )
        .unwrap()
        .0;
    }
    let mut s = compile_playback(&session.project, &session.perf, None);
    for shape in [Shape::Random, Shape::Step] {
        lanes(&mut s, shape);
        for block in [7, 53, 128] {
            let heard = controls(&s, block, 100, 0.);
            assert_eq!(heard[10..50], heard[50..90]);
        }
        s.modulators.clear();
    }
    lanes(&mut s, Shape::Envelope);
    let first = controls(&s, 1, 100, 0.);
    for block in [7, 53, 128] {
        assert_eq!(controls(&s, block, 100, 0.), first);
    }
    for tick in [10, 50, 90] {
        assert_eq!(first[tick].1, 0);
        assert_eq!(first[tick + 4].1, 100);
    }
    for tick in [30, 70] {
        assert_eq!(first[tick].1, 60);
        assert_eq!(first[tick + 8].1, 0);
    }
}

#[test]
fn live_taps_reach_midi_and_the_instrument_in_order_even_with_one_frame() {
    use crate::clock::send_midi;
    use crate::model::routing::Msg;
    use std::time::Instant;

    let mut snapshot = snap(120.0, 0.0, 128, vec![]);
    snapshot.epoch = 8;
    let key = |kind| OutEvent {
        frame: 0,
        track: TrackId(0),
        kind,
    };
    let down = key(EventKind::NoteOn { pitch: 60, vel: 77 });
    let loud = key(EventKind::NoteOn {
        pitch: 60,
        vel: 111,
    });
    let up = key(EventKind::NoteOff { pitch: 60 });
    let high = key(EventKind::NoteOn { pitch: 72, vel: 80 });
    let cc = |controller, value| {
        key(EventKind::from_midi(Msg::Control {
            channel: 0,
            controller,
            value,
        })
        .unwrap())
    };
    let cut = |controller| cc(controller, 0);
    let hold = cc(64, 127);

    for input in [
        &[down, up][..],
        &[up, down],
        &[up, hold],
        &[hold, up],
        &[hold, up, cut(64), down],
        &[down, up, loud],
        &[down, up, loud, up],
        &[down, cut(120)],
        &[high, down, cut(123), loud],
        &[cut(123), high, cut(120), down],
    ] {
        for frames in [1, 128] {
            for plan in [7, 8] {
                let mut out = Events::with_capacity(16);
                let mut state = RenderState::default();
                let (mut midi, mut sent) = rtrb::RingBuffer::new(16);
                out.set_mix_plan(plan);
                let live = input.iter().map(|&event| (8, event));
                render_with_live(&snapshot, None, &mut state, frames, 48_000., &mut out, live);
                send_midi(&mut midi, &out, Instant::now(), 48_000., 8, None);
                let wire: Vec<_> = std::iter::from_fn(|| sent.pop().ok())
                    .map(|timed| (timed.epoch, timed.track, timed.kind))
                    .collect();
                assert_eq!(
                    wire,
                    input
                        .iter()
                        .map(|e| (8, e.track, e.kind))
                        .collect::<Vec<_>>()
                );
                let plugin = out.for_mix_plan(plan, 8, None);
                if plan == 8 {
                    assert_eq!(plugin, input);
                } else {
                    assert!(plugin.is_empty());
                    out.set_mix_plan(8);
                    render_block(&snapshot, None, &mut state, frames, 48_000., &mut out);
                    assert!(out.midi_events(8, None).next().is_none());
                    let held = input
                        .last()
                        .filter(|e| matches!(e.kind, EventKind::NoteOn { .. }));
                    assert!(out.for_mix_plan(8, 8, None).iter().eq(held));
                }
            }
        }
    }
}

#[test]
fn a_pedal_after_all_notes_off_cannot_sustain_the_released_keys() {
    use crate::model::routing::Msg;
    let snapshot = snap(120., 0., 128, vec![]);
    let cc = |controller, value| {
        EventKind::from_midi(Msg::Control {
            channel: 0,
            controller,
            value,
        })
        .unwrap()
    };
    let down = EventKind::NoteOn { pitch: 60, vel: 77 };
    let check = |input: &[EventKind], expected: &[EventKind]| {
        let mut state = RenderState::default();
        let mut out = Events::with_capacity(expected.len());
        let live = input.iter().map(|&kind| {
            (
                snapshot.epoch,
                OutEvent {
                    frame: 0,
                    track: TrackId(0),
                    kind,
                },
            )
        });
        render_with_live(&snapshot, None, &mut state, 128, 48_000., &mut out, live);
        let got: Vec<_> = out.as_slice().iter().map(|e| e.kind).collect();
        assert_eq!(got, expected, "{input:?}");
        assert_eq!(out.dropped as usize, input.len() - expected.len());
    };
    for stop in [cc(120, 0), cc(123, 0), EventKind::NoteOff { pitch: 60 }] {
        for pedal in [64, 66, 67, 69] {
            let hold = cc(pedal, 127);
            for input in [[down, stop, hold], [hold, down, stop]] {
                check(&input, &input);
                check(&input, &[down, stop]);
            }
        }
    }
    for stop in [cc(120, 0), cc(123, 0)] {
        let program = EventKind::from_midi(Msg::Program {
            channel: 0,
            program: 2,
        })
        .unwrap();
        let (msb, lsb) = (cc(0, 3), cc(32, 4));
        check(
            &[program, lsb, msb, stop, program, lsb, msb, down],
            &[msb, lsb, program, stop, msb, lsb, program, down],
        );
    }
}

#[test]
fn a_live_cut_precedes_the_clip_attack_on_that_sample() {
    use crate::model::routing::Msg;
    let snapshot = snap(120., 0., 128, vec![n(0, 0, 64, 64)]);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(3);
    state.play_from(0.);
    let event = |kind| OutEvent {
        frame: 0,
        track: TrackId(0),
        kind,
    };
    let press = event(EventKind::NoteOn {
        pitch: 72,
        vel: 100,
    });
    let cut = event(
        EventKind::from_midi(Msg::Control {
            channel: 0,
            controller: 123,
            value: 0,
        })
        .unwrap(),
    );
    let clip = event(EventKind::NoteOn {
        pitch: 64,
        vel: 100,
    });
    let live = [press, cut].into_iter().map(|e| (snapshot.epoch, e));
    render_with_live(&snapshot, None, &mut state, 1, 48_000., &mut out, live);
    assert_eq!(out.as_slice(), [press, cut, clip]);
    assert_eq!(out.for_mix_plan(0, 0, None), [press, cut, clip]);
    assert_eq!(out.dropped, 0);
}

#[test]
fn a_channel_release_ends_only_its_tracks_envelope() {
    use crate::model::routing::Msg;
    let mut snapshot = snap(120., 0., 128, vec![]);
    lanes(&mut snapshot, Shape::Envelope);
    for (track, controller, held) in [
        (0, 120, false),
        (0, 123, false),
        (1, 123, true),
        (0, 121, true),
    ] {
        let mut state = RenderState::default();
        let mut out = Events::with_capacity(64);
        let down = EventKind::NoteOn { pitch: 60, vel: 77 };
        let release = EventKind::from_midi(Msg::Control {
            channel: 0,
            controller,
            value: 0,
        })
        .unwrap();
        let live = [(0, down), (track, release)]
            .into_iter()
            .map(|(track, kind)| {
                (
                    snapshot.epoch,
                    OutEvent {
                        frame: 0,
                        track: TrackId(track),
                        kind,
                    },
                )
            });
        render_with_live(&snapshot, None, &mut state, 16, 1920., &mut out, live);
        render_block(&snapshot, None, &mut state, 16, 1920., &mut out);
        assert_eq!(
            out.as_slice().iter().any(|e| matches!(
                e.kind,
                EventKind::ModCc {
                    value: Some(1..),
                    ..
                }
            )),
            held,
            "track {track} CC{controller}"
        );
    }
}

#[test]
fn a_tap_cannot_consume_the_wire_slot_needed_to_release_it_or_a_held_key() {
    use crate::{clock::send_midi, midi::io::route, midi::seq::Addr};
    use std::{collections::HashMap, time::Instant};

    let snapshot = snap(120., 0., 128, vec![]);
    let track = TrackId(0);
    let dest = Some((Addr { client: 2, port: 0 }, 1));
    let press = |pitch| EventKind::NoteOn { pitch, vel: 80 };
    let up = |pitch| EventKind::NoteOff { pitch };
    for held in [false, true] {
        let mut out = Events::with_capacity(8);
        let input = [press(63), up(63)]
            .into_iter()
            .chain(held.then_some(up(65)));
        let live = input.map(|kind| {
            (
                snapshot.epoch,
                OutEvent {
                    frame: 0,
                    track,
                    kind,
                },
            )
        });
        render_with_live(
            &snapshot,
            None,
            &mut RenderState::default(),
            128,
            48_000.,
            &mut out,
            live,
        );
        for slots in 1..=3 {
            let mut sounding = HashMap::new();
            if held {
                route(&mut sounding, track, press(65), dest).unwrap();
            }
            let (mut ring, mut wire) = rtrb::RingBuffer::new(slots);
            send_midi(
                &mut ring,
                &out,
                Instant::now(),
                48_000.,
                snapshot.epoch,
                None,
            );
            let mut played = Vec::new();
            while let Ok(event) = wire.pop() {
                if route(&mut sounding, event.track, event.kind, dest).is_some() {
                    played.push(event.kind);
                }
            }
            assert!(sounding.is_empty(), "held={held}, slots={slots}");
            assert_eq!(played.contains(&press(63)), slots >= 2 + usize::from(held));
        }
    }
}

#[test]
fn a_held_key_keeps_its_pedal_order_before_a_clip_retrigger() {
    use crate::model::routing::Msg;
    let mut snapshot = snap(120., 0., 128, vec![n(0, 1, 16, 60)]);
    lanes(&mut snapshot, Shape::Envelope);
    let key = |kind| {
        (
            snapshot.epoch,
            OutEvent {
                frame: 0,
                track: TrackId(0),
                kind,
            },
        )
    };
    let hit = EventKind::NoteOn {
        pitch: 60,
        vel: 100,
    };
    let up = EventKind::NoteOff { pitch: 60 };
    for controller in [64, 66, 67, 69] {
        let hold = EventKind::from_midi(Msg::Control {
            channel: 0,
            controller,
            value: 127,
        })
        .unwrap();
        for pair in [[hold, up], [up, hold]] {
            let mut state = RenderState::default();
            state.play_from(0.);
            let mut out = Events::with_capacity(32);
            // One tick per block. The clip retriggers the held key in block two.
            for block in [&[hit][..], &pair] {
                let live = block.iter().copied().map(key);
                render_with_live(&snapshot, None, &mut state, 1, 1920., &mut out, live);
            }
            let heard: Vec<_> = out
                .as_slice()
                .iter()
                .filter_map(|e| match e.kind {
                    EventKind::NoteOn { .. }
                    | EventKind::NoteOff { .. }
                    | EventKind::Expression(_) => Some(e.kind),
                    _ => None,
                })
                .collect();
            assert_eq!(heard, [pair[0], pair[1], hit]);
        }
    }
}

#[test]
fn a_live_tap_releases_its_envelope_and_leaves_prior_key_ups_before_programs() {
    use crate::model::routing::Msg;
    let mut snapshot = snap(120.0, 0.0, 128, vec![]);
    lanes(&mut snapshot, Shape::Envelope);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(64);
    let down = EventKind::NoteOn { pitch: 60, vel: 77 };
    let up = EventKind::NoteOff { pitch: 60 };
    let program = EventKind::from_midi(Msg::Program {
        channel: 0,
        program: 2,
    })
    .unwrap();
    // Both routes use the same pitch. Only the tap's release follows the press.
    let live = [(0, program), (0, down), (1, up), (0, up)]
        .into_iter()
        .map(|(track, kind)| {
            (
                snapshot.epoch,
                OutEvent {
                    frame: 0,
                    track: TrackId(track),
                    kind,
                },
            )
        });
    render_with_live(&snapshot, None, &mut state, 16, 1920., &mut out, live);
    let heard: Vec<_> = out
        .as_slice()
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::NoteOn { .. } | EventKind::NoteOff { .. } | EventKind::Expression(_) => {
                Some((e.track.0, e.kind))
            }
            _ => None,
        })
        .collect();
    assert_eq!(heard, [(1, up), (0, program), (0, down), (0, up)]);
    render_block(&snapshot, None, &mut state, 16, 1920., &mut out);
    assert!(!out.as_slice().iter().any(|e| matches!(
        e.kind,
        EventKind::ModCc {
            value: Some(1..),
            ..
        }
    )));
}

#[test]
fn a_deferred_clip_release_does_not_reverse_a_live_tap() {
    let snapshot = snap(120.0, 0.0, 3840, vec![n(0, 0, 1, 41)]);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(3);
    let note = |kind| OutEvent {
        frame: 0,
        track: TrackId(0),
        kind,
    };
    let clip_up = note(EventKind::NoteOff { pitch: 41 });
    let press = note(EventKind::NoteOn { pitch: 60, vel: 77 });
    let up = note(EventKind::NoteOff { pitch: 60 });
    let block = |out: &mut Events, state: &mut RenderState, keys: [OutEvent; 2]| {
        let live = keys.into_iter().map(|event| (snapshot.epoch, event));
        render_with_live(&snapshot, None, state, 64, 48_000., out, live);
    };
    // Two live events leave room for the clip's attack but not its release.
    state.play_from(0.);
    block(&mut out, &mut state, [up, up]);
    assert!(matches!(
        out.as_slice()[2].kind,
        EventKind::NoteOn { pitch: 41, .. }
    ));
    block(&mut out, &mut state, [press, up]);
    assert_eq!(out.as_slice(), [clip_up, press, up]);
    assert_eq!(out.dropped, 0);
}
