use std::sync::Arc;

use serde_json::{Value, json};

use super::{editing_tests::edit, timeline_tests::rendered};
use crate::command::Session;
use crate::model::{AutoPoint, Automation, ParamTarget, TrackId, routing::Msg};
use crate::sequencer::render::{EventKind, Events, RenderState, compile_playback, render_block};

fn keys() -> Session {
    edit(
        Session::default(),
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"bars":1,"notes":[{"start":0,"len":12,"pitch":60}]},
            {"cmd":"launch_clip","clip":1},
            {"cmd":"play"}
        ]),
    )
}

fn lane(kind: Value, points: Value) -> Value {
    json!({"cmd":"set_midi_lane","clip":1,"lane":kind,"points":points})
}

fn cc(controller: u8, value: u8) -> Msg {
    Msg::Control {
        channel: 0,
        controller,
        value,
    }
}

fn expression(kind: EventKind) -> Option<Msg> {
    match kind {
        EventKind::Expression(e) => Some(e.message()),
        _ => None,
    }
}

fn messages(s: &Session, block: u32, ticks: u32) -> Vec<(u32, Msg)> {
    rendered(s, block, ticks)
        .into_iter()
        .filter_map(|(at, k)| Some((at, expression(k)?)))
        .collect()
}

#[test]
fn bank_then_program_then_automation_then_expression_then_note() {
    let s = edit(
        keys(),
        json!([
            lane(
                json!({"kind":"cc","controller":74}),
                json!([{"tick":0,"value":65}])
            ),
            lane(json!({"kind":"program"}), json!([{"tick":0,"value":12}])),
            lane(
                json!({"kind":"cc","controller":32}),
                json!([{"tick":0,"value":5}])
            ),
            lane(
                json!({"kind":"cc","controller":0}),
                json!([{"tick":0,"value":4}])
            ),
            lane(
                json!({"kind":"channel_pressure"}),
                json!([{"tick":0,"value":85}])
            ),
            lane(
                json!({"kind":"poly_pressure","key":60}),
                json!([{"tick":0,"value":27}])
            )
        ]),
    );
    let mut snap = compile_playback(&s.project, &s.perf, None);
    snap.tracks[0].automation = Arc::new(vec![Automation {
        target: ParamTarget {
            insert: None,
            id: 8,
        },
        points: vec![AutoPoint {
            tick: 0,
            value: 0.75,
        }],
    }]);
    let mut state = RenderState::default();
    state.play_from(0.);
    let mut events = Events::with_capacity(16);
    render_block(&snap, None, &mut state, 128, 48_000., &mut events);
    let block = events.as_slice();
    assert_eq!(block.len(), 8);
    assert!(block.iter().all(|e| e.track == TrackId(0) && e.frame == 0));
    assert_eq!(expression(block[0].kind), Some(cc(0, 4)));
    assert_eq!(expression(block[1].kind), Some(cc(32, 5)));
    assert_eq!(
        expression(block[2].kind),
        Some(Msg::Program {
            channel: 0,
            program: 12
        })
    );
    assert!(matches!(
        block[3].kind,
        EventKind::Param {
            id: 8,
            value: 0.75,
            ..
        }
    ));
    assert_eq!(expression(block[4].kind), Some(cc(74, 65)));
    assert_eq!(
        expression(block[5].kind),
        Some(Msg::ChannelPressure {
            channel: 0,
            value: 85
        })
    );
    assert_eq!(
        expression(block[6].kind),
        Some(Msg::PolyPressure {
            channel: 0,
            key: 60,
            value: 27
        })
    );
    assert!(matches!(block[7].kind, EventKind::NoteOn { pitch: 60, .. }));
}

#[test]
fn linear_messages_obey_the_64th_grid_and_only_changed_midi_values_sound() {
    let s = edit(
        keys(),
        json!([
            lane(
                json!({"kind":"cc","controller":2}),
                json!([
                    {"tick":5,"value":10,"shape":"linear"},
                    {"tick":125,"value":12},
                    {"tick":135,"value":12},
                    {"tick":140,"value":11}
                ])
            ),
            lane(
                json!({"kind":"pitch_bend"}),
                json!([
                    {"tick":0,"value":-8192,"shape":"linear"},
                    {"tick":120,"value":8191}
                ])
            )
        ]),
    );
    let bend = |value| Msg::PitchBend { channel: 0, value };
    for block in [1, 17, 64, 256] {
        assert_eq!(
            messages(&s, block, 200),
            [
                (0, bend(-8192)),
                (5, cc(2, 10)),
                (30, bend(-4096)),
                (35, cc(2, 11)),
                (60, bend(-1)),
                (90, bend(4095)),
                (95, cc(2, 12)),
                (120, bend(8191)),
                (140, cc(2, 11))
            ],
            "block {block}"
        );
    }
}

#[test]
fn a_seek_chases_known_values_before_the_first_note_and_stop_sends_no_controllers() {
    let s = edit(
        keys(),
        json!([
            lane(json!({"kind":"cc","controller":11}), json!([{"tick":60,"value":21},{"tick":180,"value":65}])),
            lane(json!({"kind":"cc","controller":12}), json!([{"tick":240,"value":73}])),
            {"cmd":"add_notes","clip":1,"notes":[{"start":120,"len":32,"pitch":64}]}
        ]),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(16);
    for _ in 0..2 {
        state.play_from(120.);
        render_block(&snap, None, &mut state, 16, 1920., &mut out);
        assert_eq!(out.as_slice().len(), 2);
        assert_eq!(expression(out.as_slice()[0].kind), Some(cc(11, 21)));
        assert!(matches!(
            out.as_slice()[1].kind,
            EventKind::NoteOn { pitch: 64, .. }
        ));
        state.stop();
        render_block(&snap, None, &mut state, 16, 1920., &mut out);
        assert!(
            out.as_slice()
                .iter()
                .all(|e| matches!(e.kind, EventKind::NoteOff { .. }))
        );
    }
}

#[test]
fn timeline_offsets_and_nonzero_loop_starts_chase_each_lane_on_the_landing_sample() {
    let s = edit(
        keys(),
        json!([
            lane(json!({"kind":"cc","controller":7}), json!([{"tick":10,"value":1},{"tick":130,"value":2},{"tick":230,"value":3}])),
            {"cmd":"place_clip","clip":1,"start":100,"offset":100,"len":640},
            {"cmd":"set_loop_region","region":{"start":150,"end":300}},
            {"cmd":"play_timeline"}
        ]),
    );
    for block in [1, 83, 512] {
        assert_eq!(
            messages(&s, block, 512),
            [
                (100, cc(7, 1)),
                (130, cc(7, 2)),
                (230, cc(7, 3)),
                (300, cc(7, 2)),
                (380, cc(7, 3)),
                (450, cc(7, 2))
            ],
            "block {block}"
        );
    }
}

fn first_frame(s: &Session, start: u32) -> Vec<EventKind> {
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(16);
    state.play_from(f64::from(start));
    render_block(&snap, None, &mut state, 8, 1920., &mut out);
    out.as_slice()
        .iter()
        .filter(|e| e.frame == 0)
        .map(|e| e.kind)
        .collect()
}

#[test]
fn a_seek_or_timeline_wrap_before_the_first_point_chases_the_previous_pass() {
    let s = edit(
        keys(),
        json!([lane(
            json!({"kind":"cc","controller":11}),
            json!([{"tick":120,"value":65},{"tick":240,"value":97}])
        )]),
    );
    assert!(matches!(
        first_frame(&s, 0).as_slice(),
        [EventKind::NoteOn { pitch: 60, .. }]
    ));
    assert_eq!(
        messages(&s, 73, 3850),
        [(120, cc(11, 65)), (240, cc(11, 97))]
    );
    assert_eq!(expression(first_frame(&s, 3840 + 120)[0]), Some(cc(11, 65)));
    assert!(
        matches!(first_frame(&s,3840).as_slice(),[c,EventKind::NoteOn{pitch:60,..}] if expression(*c)==Some(cc(11,97)))
    );
    let s = edit(
        s,
        json!([
            {"cmd":"place_clip","clip":1,"start":0,"len":7680},
            {"cmd":"set_loop_region","region":{"start":3840,"end":4020}},
            {"cmd":"play_timeline"}
        ]),
    );
    for block in [1, 137, 512] {
        assert_eq!(
            messages(&s, block, 4060),
            [
                (120, cc(11, 65)),
                (240, cc(11, 97)),
                (3960, cc(11, 65)),
                (4020, cc(11, 97))
            ]
        );
    }
}

fn program(program: u8) -> Msg {
    Msg::Program {
        channel: 0,
        program,
    }
}

#[test]
fn the_same_program_is_quiet_across_loops_but_chased_on_every_locate() {
    let s = edit(
        keys(),
        json!([lane(
            json!({"kind":"program"}),
            json!([{"tick":30,"value":7}])
        )]),
    );
    for block in [1, 113, 512] {
        assert_eq!(messages(&s, block, 7800), [(30, program(7))]);
    }
    let s = edit(
        s,
        json!([
            {"cmd":"place_clip","clip":1,"start":0,"len":7680},
            {"cmd":"set_loop_region","region":{"start":3840,"end":4020}},
            {"cmd":"play_timeline"}
        ]),
    );
    assert_eq!(messages(&s, 137, 4300), [(30, program(7))]);
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(16);
    for start in [0., 3840., 3840.] {
        state.play_from(start);
        render_block(&snap, None, &mut state, 128, 1920., &mut out);
        let sent: Vec<_> = out
            .as_slice()
            .iter()
            .filter_map(|e| Some((e.frame, expression(e.kind)?)))
            .collect();
        assert_eq!(sent, [(if start == 0. { 30 } else { 0 }, program(7))]);
    }
}

#[test]
fn the_same_program_in_a_new_bank_reaches_the_track() {
    let s = edit(
        keys(),
        json!([
            lane(
                json!({"kind":"cc","controller":0}),
                json!([{"tick":0,"value":1},{"tick":120,"value":2}])
            ),
            lane(
                json!({"kind":"cc","controller":32}),
                json!([{"tick":0,"value":23},{"tick":240,"value":24}])
            ),
            lane(
                json!({"kind":"program"}),
                json!([{"tick":0,"value":7},{"tick":120,"value":7},{"tick":240,"value":7},{"tick":360,"value":7},{"tick":480,"value":8}])
            )
        ]),
    );
    for block in [1, 37, 512] {
        assert_eq!(
            messages(&s, block, 512),
            [
                (0, cc(0, 1)),
                (0, cc(32, 23)),
                (0, program(7)),
                (120, cc(0, 2)),
                (120, program(7)),
                (240, cc(32, 24)),
                (240, program(7)),
                (480, program(8))
            ]
        );
    }
}

fn from_tick(s: &Session, start: u32, length: u32, block: u32) -> Vec<(u32, Msg)> {
    with_input(s, start, length, block, None)
}

fn with_input(
    s: &Session,
    start: u32,
    length: u32,
    block: u32,
    input: Option<(u32, Msg)>,
) -> Vec<(u32, Msg)> {
    use crate::sequencer::render::{OutEvent, render_with_live};

    let snap = compile_playback(&s.project, &s.perf, None);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(32);
    state.play_from(f64::from(start));
    let mut events = Vec::new();
    let mut offset = 0;
    while offset < length {
        let n = block.min(length - offset);
        let live = input
            .filter(|(at, _)| (offset..offset + n).contains(at))
            .map(|(at, msg)| {
                (
                    snap.epoch,
                    OutEvent {
                        track: TrackId(0),
                        frame: at - offset,
                        kind: EventKind::from_midi(msg).unwrap(),
                    },
                )
            });
        render_with_live(
            &snap,
            None,
            &mut state,
            n,
            1920.,
            &mut out,
            live.into_iter(),
        );
        events.extend(
            out.as_slice()
                .iter()
                .filter_map(|e| Some((offset + e.frame, expression(e.kind)?))),
        );
        offset += n;
    }
    events
}

#[test]
fn seeking_chases_the_selected_bank_and_keeps_each_later_byte_for_the_next_program() {
    for (msb, lsb) in [(120, 120), (120, 240), (240, 120), (240, 240)] {
        let s = edit(
            keys(),
            json!([
                lane(
                    json!({"kind":"cc","controller":0}),
                    json!([{"tick":0,"value":1},{"tick":msb,"value":2}])
                ),
                lane(
                    json!({"kind":"cc","controller":32}),
                    json!([{"tick":0,"value":23},{"tick":lsb,"value":24}])
                ),
                lane(
                    json!({"kind":"program"}),
                    json!([{"tick":0,"value":7},{"tick":240,"value":7}])
                )
            ]),
        );
        for block in [1, 37, 512] {
            assert_eq!(
                from_tick(&s, 180, 120, block),
                [
                    (0, cc(0, 1)),
                    (0, cc(32, 23)),
                    (0, program(7)),
                    (60, cc(0, 2)),
                    (60, cc(32, 24)),
                    (60, program(7)),
                ]
            );
            assert_eq!(
                from_tick(&s, 240, 41, block),
                [(0, cc(0, 2)), (0, cc(32, 24)), (0, program(7)),]
            );
        }
    }
}

fn adjacent_programs() -> Session {
    edit(
        keys(),
        json!([
            lane(json!({"kind":"cc","controller":0}), json!([{"tick":0,"value":1},{"tick":120,"value":2}])),
            lane(json!({"kind":"cc","controller":32}), json!([{"tick":0,"value":23},{"tick":120,"value":24}])),
            lane(json!({"kind":"program"}), json!([{"tick":0,"value":7}])),
            {"cmd":"add_clip","track":0,"bars":1},
            {"cmd":"set_midi_lane","clip":2,"lane":{"kind":"program"},"points":[{"tick":0,"value":7}]},
            {"cmd":"place_clip","clip":1,"start":0,"len":240},
            {"cmd":"place_clip","clip":2,"start":240,"len":240},
            {"cmd":"play_timeline"}
        ]),
    )
}

#[test]
fn a_pending_bank_follows_the_track_across_placements_and_live_input() {
    let s = adjacent_programs();
    for block in [1, 37, 512] {
        let after_chase = |msg: Option<Msg>| {
            let events = with_input(&s, 180, 90, block, msg.map(|msg| (30, msg)));
            assert_eq!(
                events[..3],
                [(0, cc(0, 1)), (0, cc(32, 23)), (0, program(7))]
            );
            events[3..].to_vec()
        };
        assert_eq!(
            after_chase(None),
            [(60, cc(0, 2)), (60, cc(32, 24)), (60, program(7))]
        );
        assert_eq!(
            after_chase(Some(cc(0, 3))),
            [(30, cc(0, 3)), (60, cc(32, 24)), (60, program(7))]
        );
        assert_eq!(
            after_chase(Some(cc(32, 25))),
            [(30, cc(32, 25)), (60, cc(0, 2)), (60, program(7))]
        );
        assert_eq!(
            with_input(&s, 180, 90, block, Some((60, cc(32, 25))))[3..],
            [(60, cc(0, 2)), (60, cc(32, 25)), (60, program(7))]
        );
        assert_eq!(
            after_chase(Some(program(9))),
            [
                (30, cc(0, 2)),
                (30, cc(32, 24)),
                (30, program(9)),
                (60, program(7))
            ]
        );
    }
}

#[test]
fn a_seek_restores_the_old_patch_before_the_first_live_byte() {
    let s = adjacent_programs();
    for block in [1, 37, 512] {
        for (msg, next) in [(cc(0, 3), cc(32, 24)), (cc(32, 25), cc(0, 2))] {
            assert_eq!(
                with_input(&s, 180, 90, block, Some((0, msg))),
                [
                    (0, cc(0, 1)),
                    (0, cc(32, 23)),
                    (0, program(7)),
                    (0, msg),
                    (60, next),
                    (60, program(7)),
                ]
            );
        }
        assert_eq!(
            with_input(&s, 180, 90, block, Some((0, program(9)))),
            [
                (0, cc(0, 1)),
                (0, cc(32, 23)),
                (0, program(7)),
                (0, cc(0, 2)),
                (0, cc(32, 24)),
                (0, program(9)),
                (60, program(7)),
            ]
        );
        // A program authored on the cursor still follows same-frame bank selects.
        assert_eq!(
            with_input(&s, 240, 16, block, Some((0, cc(0, 3)))),
            [(0, cc(0, 3)), (0, program(7))]
        );
    }
}

#[test]
fn an_earlier_lane_value_cannot_overwrite_input_on_the_seek_frame() {
    let bend = |value| Msg::PitchBend { channel: 0, value };
    let pressure = |value| Msg::ChannelPressure { channel: 0, value };
    let key = |value| Msg::PolyPressure {
        channel: 0,
        key: 60,
        value,
    };
    for (kind, old, fresh) in [
        (json!({"kind":"cc","controller":11}), cc(11, 72), cc(11, 99)),
        (json!({"kind":"cc","controller":64}), cc(64, 72), cc(64, 99)),
        (json!({"kind":"pitch_bend"}), bend(72), bend(-1234)),
        (
            json!({"kind":"channel_pressure"}),
            pressure(72),
            pressure(99),
        ),
        (json!({"kind":"poly_pressure","key":60}), key(72), key(99)),
    ] {
        let s = edit(
            keys(),
            json!([lane(kind, json!([{"tick":120,"value":72}]))]),
        );
        for start in [180, 3840] {
            assert_eq!(
                with_input(&s, start, 32, 32, Some((0, fresh))),
                [(0, old), (0, fresh)]
            );
        }
    }
}

#[test]
fn a_full_buffer_drops_the_program_without_losing_its_pending_bank() {
    use crate::sequencer::render::{OutEvent, render_with_live};

    let s = adjacent_programs();
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(3);
    state.play_from(180.);
    render_block(&snap, None, &mut state, 60, 1920., &mut out);
    let mut full = Events::with_capacity(2);
    render_block(&snap, None, &mut state, 1, 1920., &mut full);
    assert!(full.as_slice().is_empty());
    assert_eq!(full.dropped, 1);
    let next = OutEvent {
        track: TrackId(0),
        frame: 0,
        kind: EventKind::from_midi(program(9)).unwrap(),
    };
    render_with_live(
        &snap,
        None,
        &mut state,
        1,
        1920.,
        &mut out,
        std::iter::once((snap.epoch, next)),
    );
    assert_eq!(
        out.as_slice()
            .iter()
            .filter_map(|e| expression(e.kind))
            .collect::<Vec<_>>(),
        [cc(0, 2), cc(32, 24), program(9)]
    );
}

#[test]
fn a_new_bank_overrides_the_pending_selection_across_a_wrap() {
    let s = edit(
        keys(),
        json!([
            lane(
                json!({"kind":"cc","controller":0}),
                json!([{"tick":90,"value":1},{"tick":210,"value":2},{"tick":310,"value":3}])
            ),
            lane(
                json!({"kind":"program"}),
                json!([{"tick":120,"value":7},{"tick":250,"value":9}])
            )
        ]),
    );
    for block in [1, 37, 512] {
        assert_eq!(
            from_tick(&s, 3840, 180, block),
            [
                (0, cc(0, 2)),
                (0, program(9)),
                (90, cc(0, 1)),
                (120, program(7)),
            ]
        );
    }
}

fn pedalled(controller: u8) -> Session {
    edit(
        keys(),
        json!([lane(
            json!({"kind":"cc","controller":controller}),
            json!([{"tick":8,"value":127},{"tick":24,"value":0}])
        )]),
    )
}

#[test]
fn seeking_into_a_held_pedal_lifts_the_old_press_before_restoring_it() {
    let s = pedalled(64);
    let snap = compile_playback(&s.project, &s.perf, None);
    let mut out = Events::with_capacity(16);
    let mut state = RenderState::default();
    state.play_from(0.);
    render_block(&snap, None, &mut state, 16, 1920., &mut out);
    state.play_from(12.);
    render_block(&snap, None, &mut state, 1, 1920., &mut out);
    let sent = |out: &Events| {
        out.as_slice()
            .iter()
            .filter_map(|e| expression(e.kind))
            .collect::<Vec<_>>()
    };
    assert_eq!(sent(&out), [cc(64, 0), cc(64, 127)]);
    state.stop();
    render_block(&snap, None, &mut state, 1, 1920., &mut out);
    assert_eq!(sent(&out), [cc(64, 0)]);
}

#[test]
fn stop_mute_and_cut_lift_only_a_pedal_the_clip_held() {
    for pedal in [64, 66, 67, 69] {
        let s = pedalled(pedal);
        let snap = compile_playback(&s.project, &s.perf, None);
        for at in [4, 16, 30] {
            for change in [
                None,
                Some(json!({"cmd":"stop_clip","track":0})),
                Some(json!({"cmd":"set_mix","track":0,"mute":true})),
            ] {
                let mut out = Events::with_capacity(16);
                let mut state = RenderState::default();
                state.play_from(0.);
                render_block(&snap, None, &mut state, at, 1920., &mut out);
                let dest = change.map(|cmd| {
                    let changed = edit(s.clone(), json!([cmd]));
                    compile_playback(&changed.project, &changed.perf, None)
                });
                if dest.is_none() {
                    state.stop();
                }
                render_block(&snap, dest.as_ref(), &mut state, 32, 1920., &mut out);
                let sent: Vec<_> = out
                    .as_slice()
                    .iter()
                    .filter_map(|e| Some((e.frame, e.track, expression(e.kind)?)))
                    .collect();
                let want = (at == 16).then_some((0, TrackId(0), cc(pedal, 0)));
                assert!(sent.iter().copied().eq(want), "CC{pedal} at {at}: {sent:?}");
                render_block(
                    dest.as_ref().unwrap_or(&snap),
                    None,
                    &mut state,
                    32,
                    1920.,
                    &mut out,
                );
                assert!(out.as_slice().iter().all(|e| expression(e.kind).is_none()));
            }
        }
        let s = edit(
            s,
            json!([{"cmd":"place_clip","clip":1,"start":0,"len":18},{"cmd":"play_timeline"}]),
        );
        assert_eq!(
            messages(&s, 64, 64),
            [(8, cc(pedal, 127)), (18, cc(pedal, 0))]
        );
    }
}

#[test]
fn live_and_clip_pedals_release_only_when_the_last_player_lifts() {
    use crate::sequencer::render::{OutEvent, render_with_live};
    for pedal in [64, 66, 67, 69] {
        let session = pedalled(pedal);
        let snap = compile_playback(&session.project, &session.perf, None);
        let cut = edit(session, json!([{"cmd":"stop_clip","track":0}]));
        let stopped = compile_playback(&cut.project, &cut.perf, None);
        // A nonzero source channel still reaches the track's instrument channel.
        let keyboard = |value| cc(pedal, value).on_channel(3);
        for keyboard_first in [false, true] {
            for lift_first in [false, true] {
                for natural in [false, true] {
                    let mut state = RenderState::default();
                    state.play_from(0.);
                    let mut out = Events::with_capacity(16);
                    let mut send = |current: &_, next: Option<&_>, frames, msg: Option<Msg>| {
                        let input = msg.map(|msg| {
                            (
                                snap.epoch,
                                OutEvent {
                                    track: TrackId(0),
                                    frame: 0,
                                    kind: EventKind::from_midi(msg).unwrap(),
                                },
                            )
                        });
                        render_with_live(
                            current,
                            next,
                            &mut state,
                            frames,
                            1920.,
                            &mut out,
                            input.into_iter(),
                        );
                        out.as_slice()
                            .iter()
                            .filter_map(|e| expression(e.kind))
                            .collect::<Vec<_>>()
                    };
                    let mut heard = send(&snap, None, 12, keyboard_first.then(|| keyboard(100)));
                    heard.extend(send(
                        &snap,
                        None,
                        4,
                        (!keyboard_first).then(|| keyboard(100)),
                    ));
                    let mut want = [cc(pedal, 127), keyboard(100)];
                    if keyboard_first {
                        want.reverse();
                    }
                    assert_eq!(heard, want);
                    if lift_first {
                        assert!(send(&snap, None, 1, Some(keyboard(12))).is_empty());
                    }
                    let release = send(&snap, (!natural).then_some(&stopped), 16, None);
                    if lift_first {
                        assert_eq!(release, [cc(pedal, 0)]);
                    } else {
                        assert!(release.is_empty());
                        let current = if natural { &snap } else { &stopped };
                        assert_eq!(send(current, None, 1, Some(keyboard(12))), [keyboard(12)]);
                    }
                }
            }
        }
    }
}

#[test]
fn a_clip_pedal_release_defers_instead_of_displacing_a_live_key_up() {
    use crate::sequencer::render::{OutEvent, render_with_live};
    let s = pedalled(64);
    let snap = compile_playback(&s.project, &s.perf, None);
    for direct in [true, false] {
        let mut state = RenderState::default();
        state.play_from(0.);
        let mut out = Events::with_capacity(1);
        let mut pedal = vec![];
        let mut live = 0;
        for start in (0..72).step_by(6) {
            let competing = (!direct && start == 24).then_some((
                snap.epoch,
                OutEvent {
                    frame: 0,
                    track: TrackId(0),
                    kind: EventKind::NoteOff { pitch: 62 },
                },
            ));
            render_with_live(
                &snap,
                None,
                &mut state,
                6,
                1920.,
                &mut out,
                competing.into_iter(),
            );
            for e in out.as_slice() {
                if let Some(msg) = expression(e.kind) {
                    pedal.push((start + e.frame, msg));
                }
                if matches!(e.kind, EventKind::NoteOff { pitch: 62 }) {
                    live += 1;
                }
            }
        }
        assert_eq!(live, usize::from(!direct));
        assert_eq!(
            pedal,
            [(8, cc(64, 127)), (if direct { 24 } else { 30 }, cc(64, 0))]
        );
    }
}

#[test]
fn the_second_half_keeps_the_ramp_grid_when_the_cut_is_between_samples() {
    let source = edit(
        keys(),
        json!([lane(
            json!({"kind":"cc","controller":11}),
            json!([{"tick":0,"value":0,"shape":"linear"},{"tick":300,"value":100}])
        )]),
    );
    let s = edit(
        source.clone(),
        json!([
            {"cmd":"split_clip","clip":1,"at":107},
            {"cmd":"launch_clip","clip":2}
        ]),
    );
    let expected: Vec<_> = messages(&source, 257, 320)
        .into_iter()
        .filter(|(tick, _)| *tick >= 107)
        .map(|(tick, msg)| (tick - 107, msg))
        .collect();
    for block in [1, 13, 64, 256] {
        let heard = messages(&s, block, 213);
        assert_eq!(heard[0], (0, cc(11, 36)));
        assert_eq!(&heard[1..], expected);
    }

    // Editing the endpoint replaces the cut line, including its sampling grid.
    let (_, cut) = s.project.clip(crate::model::ClipId(2)).unwrap();
    let lane = crate::model::MidiLane::Control { controller: 11 };
    let mut points: Vec<_> = cut.midi_lane(lane).collect();
    points[1].value = 0;
    let edited = edit(
        s,
        json!([{"cmd":"set_midi_lane","clip":2,"lane":lane,"points":points}]),
    );
    assert_eq!(
        messages(&edited, 13, 40),
        [(0, cc(11, 36)), (30, cc(11, 30))]
    );
}

#[test]
fn repeated_placements_share_the_compiled_lanes() {
    let s = edit(
        keys(),
        json!([
            lane(json!({"kind":"program"}), json!([{"tick":0,"value":7}])),
            {"cmd":"place_clip","clip":1,"start":0,"len":3840},
            {"cmd":"place_clip","clip":1,"start":3840,"len":3840},
            {"cmd":"play_timeline"}
        ]),
    );
    let snap = compile_playback(&s.project, &s.perf, None);
    let lane = &snap.song.as_ref().unwrap().lanes[&TrackId(0)];
    assert!(Arc::ptr_eq(&lane[0].midi, &lane[1].midi));
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_loopback_clip_expression_uses_the_tracks_channel_before_the_attack() {
    use crate::command::{At, Author, Command, Transaction};
    use crate::midi::seq::{Client, Input};
    use std::time::{Duration, Instant};

    let peer = Client::open("km clip expression").unwrap();
    let (handle, ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (output, events) = rtrb::RingBuffer::new(4096);
    crate::clock::spawn(ports, handle.shared().clone(), output);
    crate::midi::io::spawn(events, handle.clone());
    let channel = 8;
    let port = format!("{}:{}", peer.client(), peer.input_port());
    let cmds = [
        json!({"cmd":"add_track","name":"Keys"}),
        json!({"cmd":"set_midi_out","track":0,"port":port,"channel":channel}),
        json!({"cmd":"add_clip","track":0,"bars":1,"launch":true,"notes":[{"start":240,"len":120,"pitch":62,"vel":90}]}),
        lane(json!({"kind":"channel_pressure"}),json!([{"tick":240,"value":82}])),
        lane(json!({"kind":"program"}),json!([{"tick":240,"value":31}])),
        lane(json!({"kind":"cc","controller":0}),json!([{"tick":240,"value":3}])),
        lane(json!({"kind":"cc","controller":32}),json!([{"tick":240,"value":9}])),
        lane(json!({"kind":"pitch_bend"}),json!([{"tick":240,"value":-201}])),
        lane(json!({"kind":"poly_pressure","key":62}),json!([{"tick":240,"value":26}])),
        json!({"cmd":"play"}),
    ].into_iter().map(|cmd| serde_json::from_value(cmd).unwrap()).collect();
    handle
        .submit(Transaction {
            author: Author::User,
            label: "Play clip".into(),
            at: At::Now,
            cmds,
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut heard = Vec::new();
    while heard.len() < 7 {
        assert!(Instant::now() < deadline, "received {heard:?}");
        if let Some(Input::Midi { msg, .. }) = peer.read() {
            heard.push(msg);
        } else {
            peer.wait(Duration::from_millis(2));
        }
    }
    handle.user("Stop", Command::Stop);
    assert_eq!(
        heard,
        [
            cc(0, 3).on_channel(channel),
            cc(32, 9).on_channel(channel),
            Msg::Program {
                channel,
                program: 31
            },
            Msg::PitchBend {
                channel,
                value: -201
            },
            Msg::ChannelPressure { channel, value: 82 },
            Msg::PolyPressure {
                channel,
                key: 62,
                value: 26
            },
            Msg::NoteOn {
                channel,
                key: 62,
                velocity: 90
            },
        ]
    );
}
