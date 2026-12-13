//! When each agent works during a jam.
//!
//! A jam plays in sections.  While one section plays, the Producer plans the
//! next and the players write their clips for it; the switch happens on a
//! bar line, so a model's thinking time is never heard.  Players that have
//! delivered may also make one small change inside the playing section.
//!
//! Everything here is pure: [`schedule`] says what should start now, and
//! [`after`] says what the jam looks like once something has happened.  The
//! thread that runs the jam only carries out directives and reports events.

use std::time::Duration;

/// Sections are this long at the lowest heat ...
const CALM_BARS: f64 = 32.0;
/// ... and this long at the highest, before allowing time for the players.
const HOT_BARS: f64 = 8.0;
/// Below this heat nobody touches a playing section.
const TOUCH_HEAT: f32 = 0.3;
/// A touch must land this many bars before the switch, so it never collides
/// with the section change.
pub(crate) const TOUCH_CLEARANCE: u32 = 2;
const FIRST_BACKOFF: Duration = Duration::from_secs(5);
const LONGEST_BACKOFF: Duration = Duration::from_secs(300);

/// Where the music is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JamClock {
    /// The bar that is playing, counted from 0.
    pub bar: u32,
    pub bpm: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    Plan,
    Compose,
    Touch,
}

/// What is known about the section after the one playing.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Next {
    /// Nobody has decided what comes next.
    #[default]
    Unplanned,
    /// The Producer planned it; these players still owe their clips.
    Planned { owed: Vec<String> },
    /// Every clip is written.
    Ready,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct JamState {
    /// The bar the playing section began on.
    pub section_start: u32,
    /// Its length, extensions included.
    pub section_bars: u32,
    /// Keep playing this section while the band prepares the next one.
    pub held: bool,
    pub next: Next,
    /// Turns that are running: agent name and what it is doing.
    pub in_flight: Vec<(String, Work)>,
    /// Whether the playing section was already extended once.
    pub extended: bool,
    /// Players that made their touch in the playing section.
    pub touched: Vec<String>,
}

impl JamState {
    /// The bar line the playing section ends on.
    pub fn switch_bar(&self) -> u32 {
        self.section_start.saturating_add(self.section_bars)
    }

    fn busy(&self, agent: &str) -> bool {
        self.in_flight.iter().any(|(name, _)| name == agent)
    }
}

/// What holds the jam back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guards {
    /// Whether the session's spending limit leaves room for another section.
    pub affordable: bool,
    /// Turns that failed in a row, and how long ago the last one did.
    pub failures: u32,
    pub since_failure: Duration,
}

/// What should happen now.
#[derive(Clone, Debug, PartialEq)]
pub enum Directive {
    /// The Producer plans the next section.
    Plan,
    /// This player writes its clips for the next section.
    Compose { player: String },
    /// This player may make one small change inside the playing section.
    Touch { player: String },
    /// Switch to the next section on this bar line.
    Launch { at_bar: u32 },
    /// The next section is not ready: keep this one for `bars` more.
    Extend { bars: u32 },
    /// The spending limit is reached: end the jam.
    Stop,
}

/// What happened, for [`after`].
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Started {
        agent: String,
        work: Work,
    },
    /// The Producer planned the next section and briefed these players.
    Planned {
        players: Vec<String>,
    },
    PlanFailed,
    Composed {
        player: String,
    },
    ComposeFailed {
        player: String,
    },
    /// A touch finished, applied or not.
    Touched {
        player: String,
    },
    /// The next section started on `at_bar` and lasts `bars`.
    Launched {
        at_bar: u32,
        bars: u32,
    },
    Extended {
        bars: u32,
    },
}

/// How long a section lasts at this heat and tempo, in bars: whole phrases
/// of four, shorter when hotter, allowing at least `minimum_seconds` to compose.
/// `quarters` gives the length of each of its bars (from 0) in quarter notes
/// (3.5 in 7/8), as the meter changes along it.
pub fn section_bars(
    heat: f32,
    bpm: f64,
    minimum_seconds: u16,
    quarters: impl Fn(u32) -> f64,
) -> u32 {
    let heat = f64::from(heat.clamp(0.0, 1.0));
    let wanted = CALM_BARS + (HOT_BARS - CALM_BARS) * heat;
    // Leave time for a player to start a round after the Producer's brief.
    let minimum = f64::from(minimum_seconds).max(super::turn::ROUND_WINDOW.as_secs_f64().ceil());
    let seconds = |bar| quarters(bar).max(0.25) * 60.0 / bpm.max(1.0);
    let (mut bars, mut lasts) = (0, 0.0);
    while f64::from(bars) < wanted || lasts < minimum - 1e-9 {
        lasts += (bars..bars + 4).map(seconds).sum::<f64>();
        bars += 4;
    }
    bars
}

/// How long to wait after `failures` failed turns in a row before starting
/// another: 5 s, doubling, at most 5 minutes.
pub fn backoff(failures: u32) -> Duration {
    match failures {
        0 => Duration::ZERO,
        n => FIRST_BACKOFF
            .saturating_mul(1u32 << (n - 1).min(16))
            .min(LONGEST_BACKOFF),
    }
}

/// What should start now.  Called on every new bar and after every event.
pub fn schedule(
    clock: &JamClock,
    jam: &JamState,
    heat: f32,
    players: &[String],
    guards: &Guards,
) -> Vec<Directive> {
    // Heat zero parks the jam: the section keeps looping, nobody works.
    if heat <= 0.0 {
        return Vec::new();
    }
    if !guards.affordable {
        return vec![Directive::Stop];
    }
    let switch = jam.switch_bar();
    let last_bar = clock.bar + 1 >= switch;
    let mut out = Vec::new();

    // Switching and extending cost nothing, so a back-off never delays them.
    if last_bar && !jam.held {
        match &jam.next {
            Next::Ready => out.push(Directive::Launch {
                at_bar: (clock.bar + 1).max(switch),
            }),
            // Extended once already and at least planned: go with what
            // arrived; tracks without a new clip keep their old one.
            Next::Planned { .. } if jam.extended => {
                out.push(Directive::Launch {
                    at_bar: (clock.bar + 1).max(switch),
                });
            }
            _ => out.push(Directive::Extend {
                bars: (jam.section_bars / 2).max(2),
            }),
        }
    }
    if guards.since_failure < backoff(guards.failures) {
        return out;
    }

    match &jam.next {
        Next::Unplanned => {
            if !jam.busy(crate::agent::PRODUCER) {
                out.push(Directive::Plan);
            }
        }
        Next::Planned { owed } => {
            for player in owed.iter().filter(|p| !jam.busy(p)) {
                out.push(Directive::Compose {
                    player: player.clone(),
                });
            }
        }
        Next::Ready => {}
    }

    // A player that owes nothing for the next section may touch this one,
    // once, early enough to land well before the switch.
    let owes =
        |player: &String| matches!(&jam.next, Next::Planned { owed } if owed.contains(player));
    let planned = jam.next != Next::Unplanned;
    if heat > TOUCH_HEAT && planned && clock.bar + 1 + TOUCH_CLEARANCE <= switch {
        for player in players {
            if !owes(player) && !jam.busy(player) && !jam.touched.contains(player) {
                out.push(Directive::Touch {
                    player: player.clone(),
                });
            }
        }
    }
    out
}

/// The jam after `event`.
pub fn after(mut jam: JamState, event: Event) -> JamState {
    let done = |jam: &mut JamState, agent: &str, work: Work| {
        jam.in_flight
            .retain(|(name, w)| !(name == agent && *w == work));
    };
    match event {
        Event::Started { agent, work } => jam.in_flight.push((agent, work)),
        Event::Planned { players } => {
            done(&mut jam, crate::agent::PRODUCER, Work::Plan);
            jam.next = if players.is_empty() {
                Next::Ready
            } else {
                Next::Planned { owed: players }
            };
        }
        Event::PlanFailed => done(&mut jam, crate::agent::PRODUCER, Work::Plan),
        Event::Composed { player } => {
            done(&mut jam, &player, Work::Compose);
            if let Next::Planned { owed } = &mut jam.next {
                owed.retain(|p| p != &player);
                if owed.is_empty() {
                    jam.next = Next::Ready;
                }
            }
        }
        // It stays owed and is asked again, after the back-off.
        Event::ComposeFailed { player } => done(&mut jam, &player, Work::Compose),
        Event::Touched { player } => {
            done(&mut jam, &player, Work::Touch);
            jam.touched.push(player);
        }
        Event::Launched { at_bar, bars } => {
            // Turns still running were for the section that just started:
            // they finish as work on a section already playing.
            jam = JamState {
                section_start: at_bar,
                section_bars: bars,
                in_flight: jam.in_flight,
                ..JamState::default()
            };
        }
        Event::Extended { bars } => {
            jam.section_bars += bars;
            jam.extended = true;
        }
    }
    jam
}
