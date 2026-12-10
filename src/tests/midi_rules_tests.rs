// ─── tests/midi_rules_tests.rs ───────────────────────────────────────────────
// Route rules, the MIDI byte codec and the route commands.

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

fn port(name: &str) -> crate::model::routing::Endpoint {
    crate::model::routing::Endpoint::Port { name: name.into() }
}

#[test]
fn routes_are_checked_switched_and_kept_from_agents() {
    use crate::command::{Applied, At, Author, Command, Created, Refusal, Session, Transaction};
    use crate::model::routing::{Endpoint, RouteId};

    let run = |session: Session, author: Author, cmd: Command| -> Result<Applied, Refusal> {
        let tx = Transaction {
            author,
            label: "test".into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        crate::command::apply_tx(session, &tx, 0)
    };
    let split = rule(
        Match {
            keys: Some(Range { lo: 0, hi: 59 }),
            ..Match::default()
        },
        vec![Action::Channel { channel: 1 }],
    );
    let add = |rules| Command::AddRoute {
        from: port("Keystation"),
        to: Endpoint::Virtual {
            name: "Lower".into(),
        },
        rules,
    };
    let done = run(Session::default(), Author::User, add(Some(vec![split]))).unwrap();
    assert_eq!(done.created, [Created::Route(RouteId(0))]);
    let session = done.session;
    let route = &session.project.routes[0];
    assert!(route.enabled);
    assert_eq!(route.rules.len(), 1);

    let off = Command::SetRoute {
        route: RouteId(0),
        rules: None,
        enabled: Some(false),
    };
    let session = run(session, Author::Api, off).unwrap().session;
    assert!(!session.project.routes[0].enabled);
    assert_eq!(session.project.routes[0].rules.len(), 1, "rules stay");

    let refused = |session: &Session, author: Author, cmd: Command| {
        run(session.clone(), author, cmd).unwrap_err().to_string()
    };
    let agent = Author::Agent("Bass".into());
    let why = refused(&session, agent, add(None));
    assert!(why.contains("may not change MIDI routes"), "{why}");
    let loopback = Command::AddRoute {
        from: port("Keystation"),
        to: port("Keystation"),
        rules: None,
    };
    let why = refused(&session, Author::User, loopback);
    assert!(why.contains("to itself"), "{why}");
    let bad_channel = rule(Match::default(), vec![Action::Channel { channel: 16 }]);
    let why = refused(&session, Author::User, add(Some(vec![bad_channel])));
    assert!(why.contains("channel 16"), "{why}");
    let empty_range = rule(
        Match {
            velocities: Some(Range { lo: 90, hi: 10 }),
            ..Match::default()
        },
        vec![],
    );
    let why = refused(&session, Author::User, add(Some(vec![empty_range])));
    assert!(why.contains("is empty"), "{why}");
    let nameless = Command::AddRoute {
        from: port(" "),
        to: port("Synth"),
        rules: None,
    };
    assert!(refused(&session, Author::User, nameless).contains("needs a name"));

    let gone = run(
        session.clone(),
        Author::User,
        Command::RemoveRoute { route: RouteId(0) },
    );
    assert!(gone.unwrap().session.project.routes.is_empty());
    let missing = Command::RemoveRoute { route: RouteId(9) };
    assert_eq!(
        refused(&session, Author::User, missing),
        "there is no route 9"
    );
}

#[test]
fn rules_shown_for_editing_leave_out_what_they_do_not_test_and_read_back() {
    let rules = vec![rule(
        Match {
            channels: Some(vec![0, 9]),
            keys: Some(Range { lo: 36, hi: 51 }),
            ..Match::default()
        },
        vec![Action::MapNote { from: 36, to: 35 }, Action::Drop],
    )];
    let text = crate::ui::routing::rules_text(&rules);
    assert!(!text.contains("null"), "{text}");
    let back: Vec<Rule> = serde_json::from_str(&text).unwrap();
    assert_eq!(back, rules);
}

#[test]
fn bindings_are_checked_and_kept_from_agents() {
    use crate::command::{At, Author, Command, Created, Session, Transaction, apply_tx};
    use crate::model::routing::{BindingId, Endpoint};
    use crate::model::{InsertId, ParamTarget, TrackId};
    let run = |session: Session, author: Author, cmd: Command| {
        let tx = Transaction {
            author,
            label: "test".into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        apply_tx(session, &tx, 0)
    };
    let add = Command::AddTrack {
        name: "Lead".into(),
        role: None,
    };
    let session = run(Session::default(), Author::User, add).unwrap().session;
    let knob = Match {
        channels: Some(vec![1]),
        kinds: Some(vec![Kind::Control]),
        controllers: Some(Range { lo: 74, hi: 74 }),
        ..Match::default()
    };
    let bind = |target| Command::Bind {
        from: port("Knobs"),
        when: knob.clone(),
        track: TrackId(0),
        target,
    };
    let cutoff = ParamTarget {
        insert: None,
        id: 7,
    };
    let done = run(session.clone(), Author::Api, bind(cutoff)).unwrap();
    assert_eq!(done.created, [Created::Binding(BindingId(1))]);
    let refused = |author, cmd| run(session.clone(), author, cmd).unwrap_err().to_string();
    let why = refused(Author::Agent("Bass".into()), bind(cutoff));
    assert!(why.contains("may not change MIDI routes"), "{why}");
    let elsewhere = ParamTarget {
        insert: Some(InsertId(9)),
        id: 1,
    };
    assert!(refused(Author::User, bind(elsewhere)).contains("insert 9 is not on track 0"));
    let from_track = Command::Bind {
        from: Endpoint::Track { track: TrackId(0) },
        when: knob.clone(),
        track: TrackId(0),
        target: cutoff,
    };
    assert!(refused(Author::User, from_track).contains("from a port"));
    let gone = Command::Unbind {
        binding: BindingId(1),
    };
    let session = run(done.session, Author::User, gone).unwrap().session;
    assert!(session.project.bindings.is_empty());
}

#[test]
fn a_controller_rides_its_parameter_over_its_range_and_on_its_steps() {
    use crate::engine::params::Parameters;
    use km_ipc::wire::ParamInfo;
    let param = |id, steps| ParamInfo {
        id,
        min: -2.0,
        max: 2.0,
        steps,
        ..ParamInfo::default()
    };
    let bank = Parameters::new("clap:test".into(), vec![param(1, 0), param(2, 4)]);
    let rode = |id, amount| {
        assert!(bank.ride(id, amount));
        bank.current(id).unwrap()
    };
    assert_eq!(rode(1, 0), -2.0);
    assert_eq!(rode(1, 127), 2.0);
    assert!((rode(1, 64) - 2.0 / 127.0).abs() < 1e-9);
    assert_eq!(rode(2, 64), 0.0, "the middle step");
    assert_eq!(rode(2, 100), 1.0);
    assert!(!bank.ride(3, 64), "no such parameter");
}
