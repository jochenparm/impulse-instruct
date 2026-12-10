// ─── tests/midi_rules_tests.rs ───────────────────────────────────────────────
// Route rules and the MIDI byte codec.

use crate::midi::rules::{Held, apply, process};
use crate::model::routing::{Action, Kind, Match, Msg, Range, Rule};

fn on(channel: u8, key: u8, velocity: u8) -> Msg {
    Msg::NoteOn {
        channel,
        key,
        velocity,
    }
}

fn off(channel: u8, key: u8) -> Msg {
    Msg::NoteOff {
        channel,
        key,
        velocity: 0,
    }
}

fn cc(channel: u8, controller: u8, value: u8) -> Msg {
    Msg::Control {
        channel,
        controller,
        value,
    }
}

fn rule(when: Match, then: Vec<Action>) -> Rule {
    Rule { when, then }
}

/// Run messages through `rules` one after another; everything they became.
fn run(rules: &[Rule], held: &mut Held, msgs: &[Msg]) -> Vec<Msg> {
    let mut out = Vec::new();
    for &msg in msgs {
        process(rules, held, msg, &mut out);
    }
    out
}

#[test]
fn messages_round_trip_through_their_bytes() {
    let all = [
        on(3, 60, 100),
        Msg::NoteOff {
            channel: 3,
            key: 60,
            velocity: 64,
        },
        Msg::PolyPressure {
            channel: 0,
            key: 1,
            value: 2,
        },
        cc(15, 7, 127),
        Msg::Program {
            channel: 9,
            program: 42,
        },
        Msg::ChannelPressure {
            channel: 1,
            value: 5,
        },
        Msg::PitchBend {
            channel: 2,
            value: -8192,
        },
        Msg::PitchBend {
            channel: 2,
            value: 8191,
        },
        Msg::SongPosition { sixteenths: 300 },
        Msg::Clock,
        Msg::Start,
        Msg::Continue,
        Msg::Stop,
    ];
    for msg in all {
        let (bytes, n) = msg.to_bytes();
        assert_eq!(Msg::from_bytes(&bytes[..n]), Some(msg), "{msg:?}");
    }
    // A note-on at velocity 0 is a note-off; a data byte with its top bit
    // set, a short message and system exclusive are not messages.
    assert_eq!(Msg::from_bytes(&[0x91, 60, 0]), Some(off(1, 60)));
    assert_eq!(Msg::from_bytes(&[0x90, 0x80, 1]), None);
    assert_eq!(Msg::from_bytes(&[0x90, 60]), None);
    assert_eq!(Msg::from_bytes(&[0xF0, 0x7E, 0xF7]), None);
}

#[test]
fn a_match_tests_only_what_it_names() {
    let any = Match::default();
    assert!(any.matches(&Msg::Clock) && any.matches(&cc(0, 1, 2)));
    let upper = Match {
        channels: Some(vec![0]),
        keys: Some(Range { lo: 60, hi: 127 }),
        ..Match::default()
    };
    assert!(upper.matches(&on(0, 60, 1)));
    assert!(!upper.matches(&on(0, 59, 1)), "below the range");
    assert!(!upper.matches(&on(1, 60, 1)), "another channel");
    assert!(!upper.matches(&cc(0, 64, 127)), "a controller has no key");
    assert!(!upper.matches(&Msg::Clock), "the clock has no channel");
    let soft = Match {
        kinds: Some(vec![Kind::Note]),
        velocities: Some(Range { lo: 1, hi: 40 }),
        ..Match::default()
    };
    assert!(soft.matches(&on(0, 60, 40)) && !soft.matches(&on(0, 60, 41)));
    assert!(!soft.matches(&off(0, 60)), "velocities test note-ons only");
}

#[test]
fn a_note_off_follows_its_note_on_whatever_the_rules_say_by_then() {
    let up = [rule(
        Match::default(),
        vec![Action::Transpose { semitones: 12 }],
    )];
    let mut held = Held::default();
    assert_eq!(run(&up, &mut held, &[on(0, 60, 90)]), [on(0, 72, 90)]);
    // The rules changed while the key was down: the note-off still ends
    // the note that sounds.
    let down = [rule(
        Match::default(),
        vec![Action::Transpose { semitones: -5 }],
    )];
    assert_eq!(run(&down, &mut held, &[off(0, 60)]), [off(0, 72)]);
    assert!(held.is_empty());
    // Pushed past the top: dropped, and so is its note-off.
    assert_eq!(run(&up, &mut held, &[on(0, 120, 1), off(0, 120)]), []);
}

#[test]
fn a_split_drops_one_side_of_the_keyboard_but_not_the_pedal() {
    let lower_half = [rule(
        Match {
            kinds: Some(vec![Kind::Note]),
            keys: Some(Range { lo: 60, hi: 127 }),
            ..Match::default()
        },
        vec![Action::Drop],
    )];
    let mut held = Held::default();
    let played = [on(0, 48, 100), on(0, 72, 100), cc(0, 64, 127), off(0, 72)];
    assert_eq!(
        run(&lower_half, &mut held, &played),
        [on(0, 48, 100), cc(0, 64, 127)]
    );
}

#[test]
fn rules_apply_in_order_to_what_the_last_one_let_through() {
    let rules = [
        rule(Match::default(), vec![Action::Channel { channel: 9 }]),
        rule(
            Match {
                channels: Some(vec![9]),
                ..Match::default()
            },
            vec![Action::MapNote { from: 36, to: 35 }],
        ),
    ];
    let mut held = Held::default();
    assert_eq!(
        run(&rules, &mut held, &[on(0, 36, 100), on(0, 38, 100)]),
        [on(9, 35, 100), on(9, 38, 100)]
    );
}

#[test]
fn velocities_follow_their_curve_and_never_reach_zero() {
    let linear = Action::Velocity {
        min: 40,
        max: 100,
        gamma: 1.0,
    };
    let velocity = |action: &Action, v: u8| match apply(action, on(0, 60, v))[..] {
        [Msg::NoteOn { velocity, .. }] => velocity,
        ref other => panic!("{other:?}"),
    };
    assert_eq!(velocity(&linear, 127), 100);
    assert_eq!(velocity(&linear, 1), 40);
    let flat = Action::Velocity {
        min: 0,
        max: 0,
        gamma: 1.0,
    };
    assert_eq!(velocity(&flat, 100), 1);
    let soft = Action::Velocity {
        min: 0,
        max: 127,
        gamma: 2.0,
    };
    assert!(velocity(&soft, 64) < velocity(&linear, 64));
    // Only note-ons have a velocity to bend.
    assert_eq!(apply(&linear, off(0, 60)), [off(0, 60)]);
}

#[test]
fn conversions_turn_one_kind_into_another() {
    // A pad as a gate: the controller goes back to 0 with the note-off.
    let gate = [rule(
        Match::default(),
        vec![Action::ToControl { controller: 20 }],
    )];
    let mut held = Held::default();
    assert_eq!(
        run(&gate, &mut held, &[on(0, 36, 99), off(0, 36)]),
        [cc(0, 20, 99), cc(0, 20, 0)]
    );
    assert_eq!(
        apply(&Action::ToNote { key: 40 }, cc(2, 1, 70)),
        [on(2, 40, 70)]
    );
    assert_eq!(
        apply(&Action::ToNote { key: 40 }, cc(2, 1, 0)),
        [off(2, 40)]
    );
    let bend = |value| apply(&Action::ToPitchBend, cc(0, 1, value));
    assert_eq!(
        bend(0),
        [Msg::PitchBend {
            channel: 0,
            value: -8192
        }]
    );
    assert_eq!(
        bend(127),
        [Msg::PitchBend {
            channel: 0,
            value: 8191
        }]
    );
    assert_eq!(
        apply(&Action::ToProgram, on(4, 12, 1)),
        [Msg::Program {
            channel: 4,
            program: 12
        }]
    );
    assert_eq!(apply(&Action::ToProgram, off(4, 12)), []);
    assert_eq!(
        apply(&Action::ToNrpn { parameter: 300 }, cc(1, 74, 90)),
        [cc(1, 99, 2), cc(1, 98, 44), cc(1, 6, 90), cc(1, 38, 0)]
    );
    assert_eq!(
        apply(
            &Action::Emit {
                message: Msg::Start
            },
            Msg::Clock
        ),
        [Msg::Clock, Msg::Start]
    );
}

#[test]
fn releasing_a_route_ends_every_note_it_holds() {
    let layer = [rule(
        Match::default(),
        vec![Action::Emit {
            message: on(1, 60, 50),
        }],
    )];
    let mut held = Held::default();
    run(&layer, &mut held, &[on(0, 64, 80)]);
    let mut out = Vec::new();
    held.release_all(&mut out);
    assert_eq!(out, [off(0, 64), off(1, 60)]);
    assert!(held.is_empty());
}
