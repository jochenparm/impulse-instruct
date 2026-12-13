// ─── tests/schedule_tests.rs ──────────────────────────────────────────────────
// When each agent works during a jam (src/agent/schedule.rs).  Pure.

use std::time::Duration;

use crate::agent::PRODUCER;
use crate::agent::schedule::{
    Directive, Event, Guards, JamClock, JamState, Next, Work, after, backoff, schedule,
    section_bars,
};

const HEAT: f32 = 0.6;

fn players() -> Vec<String> {
    vec!["Drums".to_string(), "Bass".to_string()]
}

fn clock(bar: u32) -> JamClock {
    JamClock { bar, bpm: 120.0 }
}

fn fine() -> Guards {
    Guards {
        affordable: true,
        failures: 0,
        since_failure: Duration::ZERO,
    }
}

/// A 16-bar section that started on bar 32 (so it switches on bar 48).
fn section() -> JamState {
    JamState {
        section_start: 32,
        section_bars: 16,
        ..JamState::default()
    }
}

fn plan(bar: u32, jam: &JamState) -> Vec<Directive> {
    schedule(&clock(bar), jam, HEAT, &players(), &fine())
}

fn compose(player: &str) -> Directive {
    Directive::Compose {
        player: player.into(),
    }
}

fn touch(player: &str) -> Directive {
    Directive::Touch {
        player: player.into(),
    }
}

// ─── section length and back-off ──────────────────────────────────────────────

#[test]
fn sections_get_shorter_with_heat_in_whole_phrases() {
    assert_eq!(section_bars(0.0, 120.0, 30, |_| 4.0), 32);
    assert_eq!(section_bars(0.5, 120.0, 30, |_| 4.0), 20);
    assert_eq!(
        section_bars(1.0, 90.0, 30, |_| 4.0),
        12,
        "8 bars at 90 BPM are 21 s: too short"
    );
    assert!(section_bars(0.3, 120.0, 30, |_| 4.0) > section_bars(0.8, 120.0, 30, |_| 4.0));
    for heat in [0.0, 0.25, 0.7, 1.0, 9.0, -1.0] {
        assert_eq!(section_bars(heat, 128.0, 30, |_| 4.0) % 4, 0);
    }
}

#[test]
fn a_section_lasts_at_least_thirty_seconds_by_default() {
    // Bars in quarter notes: 4/4, 3/4, 7/8 (3.5) and 7/4.
    for (bpm, quarters) in [
        (174.0, 4.0),
        (240.0, 4.0),
        (120.0, 3.0),
        (120.0, 3.5),
        (60.0, 4.0),
        (300.0, 7.0),
    ] {
        let bars = section_bars(1.0, bpm, 30, |_| quarters);
        let seconds = f64::from(bars) * quarters * 60.0 / bpm;
        assert!(
            seconds >= 30.0,
            "{bars} bars at {bpm} BPM of {quarters} quarters last {seconds:.1} s"
        );
    }
    assert!(
        section_bars(1.0, 0.0, 30, |_| 0.0) >= 4,
        "nonsense tempo must not panic or return 0"
    );
    // A bar of 4/4, then 2/4: 2 s, then 1 s a bar at 120 BPM.
    let bars = section_bars(1.0, 120.0, 30, |bar| if bar == 0 { 4.0 } else { 2.0 });
    assert_eq!(bars, 32, "2 + 31 s");
}

#[test]
fn a_short_minimum_still_respects_heat_and_whole_phrases() {
    // At 240 BPM a 1/4 bar lasts a quarter of a second.
    assert_eq!(section_bars(0.2, 240., 8, |_| 1.), 32);
    assert_eq!(section_bars(0.2, 240., 6, |_| 1.), 28);
    assert_eq!(section_bars(1., 240., 7, |_| 1.5), 20);
    // An override below the turn deadline still leaves time to begin a round.
    assert_eq!(section_bars(1., 240., 4, |_| 0.5), 48);
}

#[test]
fn the_back_off_doubles_from_five_seconds_to_five_minutes() {
    let secs = |n| backoff(n).as_secs();
    assert_eq!(
        [secs(0), secs(1), secs(2), secs(3), secs(4)],
        [0, 5, 10, 20, 40]
    );
    assert_eq!(secs(7), 300);
    assert_eq!(secs(u32::MAX), 300);
}

// ─── one section, start to switch ─────────────────────────────────────────────

#[test]
fn a_section_runs_plan_then_compose_then_launch_on_the_bar() {
    let mut jam = section();
    // Start of the section: the Producer plans.
    assert_eq!(plan(32, &jam), [Directive::Plan]);
    jam = after(
        jam,
        Event::Started {
            agent: PRODUCER.into(),
            work: Work::Plan,
        },
    );
    assert_eq!(plan(33, &jam), [], "one plan at a time");

    // The plan names both players: each composes, at the same time.
    jam = after(jam, Event::Planned { players: players() });
    assert_eq!(plan(34, &jam), [compose("Drums"), compose("Bass")]);
    for player in players() {
        jam = after(
            jam,
            Event::Started {
                agent: player,
                work: Work::Compose,
            },
        );
    }
    assert_eq!(plan(35, &jam), []);

    // Drums delivers first and may then touch the playing section once.
    jam = after(
        jam,
        Event::Composed {
            player: "Drums".into(),
        },
    );
    assert_eq!(
        jam.next,
        Next::Planned {
            owed: vec!["Bass".into()]
        }
    );
    assert_eq!(plan(36, &jam), [touch("Drums")]);
    jam = after(
        jam,
        Event::Started {
            agent: "Drums".into(),
            work: Work::Touch,
        },
    );
    jam = after(
        jam,
        Event::Touched {
            player: "Drums".into(),
        },
    );
    assert_eq!(plan(37, &jam), [], "one touch per player per section");

    jam = after(
        jam,
        Event::Composed {
            player: "Bass".into(),
        },
    );
    assert_eq!(jam.next, Next::Ready);
    assert_eq!(plan(40, &jam), [touch("Bass")]);
    jam = after(
        jam,
        Event::Touched {
            player: "Bass".into(),
        },
    );

    // Nothing more until the last bar, then the switch for the bar line.
    assert_eq!(plan(46, &jam), []);
    assert_eq!(plan(47, &jam), [Directive::Launch { at_bar: 48 }]);

    // The new section starts clean.
    jam = after(
        jam,
        Event::Launched {
            at_bar: 48,
            bars: 20,
        },
    );
    assert_eq!((jam.section_start, jam.switch_bar()), (48, 68));
    assert_eq!(jam.next, Next::Unplanned);
    assert!(jam.touched.is_empty() && !jam.extended);
    assert_eq!(plan(48, &jam), [Directive::Plan]);
}

#[test]
fn a_plan_without_players_is_ready_at_once() {
    let jam = after(section(), Event::Planned { players: vec![] });
    assert_eq!(jam.next, Next::Ready);
}

#[test]
fn a_touch_must_leave_two_bars_before_the_switch() {
    let jam = after(section(), Event::Planned { players: vec![] });
    assert_eq!(
        plan(45, &jam),
        [touch("Drums"), touch("Bass")],
        "lands on 46"
    );
    assert_eq!(
        plan(46, &jam),
        [],
        "would land on 47, one bar before the switch"
    );
}

#[test]
fn nobody_touches_below_the_touch_heat_or_before_a_plan_exists() {
    let ready = after(section(), Event::Planned { players: vec![] });
    let cool = schedule(&clock(40), &ready, 0.3, &players(), &fine());
    assert_eq!(cool, []);
    assert_eq!(
        plan(40, &section()),
        [Directive::Plan],
        "unplanned: plan first, no touches"
    );
}

#[test]
fn a_player_that_still_owes_its_clips_composes_instead_of_touching() {
    let jam = after(
        section(),
        Event::Planned {
            players: vec!["Bass".into()],
        },
    );
    assert_eq!(plan(36, &jam), [compose("Bass"), touch("Drums")]);
}

// ─── late, failing, expensive ─────────────────────────────────────────────────

#[test]
fn a_section_that_is_not_ready_is_extended_once_then_goes_with_what_arrived() {
    let mut jam = after(section(), Event::Planned { players: players() });
    jam = after(
        jam,
        Event::Started {
            agent: "Drums".into(),
            work: Work::Compose,
        },
    );
    jam = after(
        jam,
        Event::Started {
            agent: "Bass".into(),
            work: Work::Compose,
        },
    );
    assert_eq!(plan(47, &jam), [Directive::Extend { bars: 8 }]);
    jam = after(jam, Event::Extended { bars: 8 });
    assert_eq!(jam.switch_bar(), 56);
    assert_eq!(plan(47, &jam), [], "the extension moved the switch");
    jam = after(
        jam,
        Event::Composed {
            player: "Drums".into(),
        },
    );
    // Bass never delivers: on the extended section's last bar it launches anyway.
    assert_eq!(plan(55, &jam), [Directive::Launch { at_bar: 56 }]);
}

#[test]
fn a_section_nobody_planned_keeps_playing_and_keeps_asking() {
    let mut jam = section();
    assert_eq!(
        plan(47, &jam),
        [Directive::Extend { bars: 8 }, Directive::Plan]
    );
    jam = after(jam, Event::Extended { bars: 8 });
    assert_eq!(
        plan(55, &jam),
        [Directive::Extend { bars: 12 }, Directive::Plan]
    );
}

#[test]
fn a_switch_that_was_missed_happens_on_the_next_bar_line() {
    let jam = after(section(), Event::Planned { players: vec![] });
    assert_eq!(plan(50, &jam), [Directive::Launch { at_bar: 51 }]);
}

#[test]
fn failures_delay_new_work_but_never_the_switch() {
    let mut jam = after(section(), Event::PlanFailed);
    let failing = |since| Guards {
        affordable: true,
        failures: 2,
        since_failure: Duration::from_secs(since),
    };
    let at =
        |bar, jam: &JamState, since| schedule(&clock(bar), jam, HEAT, &players(), &failing(since));
    assert_eq!(at(34, &jam, 3), [], "two failures: wait 10 s");
    assert_eq!(at(40, &jam, 11), [Directive::Plan]);
    // A ready section still switches during a back-off.
    jam = after(jam, Event::Planned { players: vec![] });
    assert_eq!(at(47, &jam, 1), [Directive::Launch { at_bar: 48 }]);
}

#[test]
fn a_failed_compose_stays_owed_and_is_asked_again() {
    let mut jam = after(
        section(),
        Event::Planned {
            players: vec!["Bass".into()],
        },
    );
    jam = after(
        jam,
        Event::Started {
            agent: "Bass".into(),
            work: Work::Compose,
        },
    );
    jam = after(
        jam,
        Event::ComposeFailed {
            player: "Bass".into(),
        },
    );
    assert_eq!(
        jam.next,
        Next::Planned {
            owed: vec!["Bass".into()]
        }
    );
    assert_eq!(plan(38, &jam)[0], compose("Bass"));
}

#[test]
fn zero_heat_parks_the_jam_and_an_empty_budget_stops_it() {
    let jam = section();
    assert_eq!(schedule(&clock(47), &jam, 0.0, &players(), &fine()), []);
    let broke = Guards {
        affordable: false,
        ..fine()
    };
    assert_eq!(
        schedule(&clock(40), &jam, HEAT, &players(), &broke),
        [Directive::Stop]
    );
}
