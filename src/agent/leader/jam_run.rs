//! The jam as the band leader runs it: starting and stopping it, and
//! carrying out what the schedule says should start now.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::{Finished, Leader, MAX_TURNS, plugins};
use crate::agent::jam::{self, Jam};
use crate::agent::schedule::{
    self, Directive, Event, Guards, JamClock, JamState, Work, schedule, section_bars,
};
use crate::agent::tools::Scope;
use crate::agent::turn::Limits;
use crate::agent::{Activity, COMMIT_WAIT, Due, Job, PRODUCER, Role, note, take_turn};
use crate::command::{At, Author, Command, Transaction};
use crate::conductor;
use crate::config;
use crate::llm::backend::{session_spent_usd, within_budget};

impl Leader {
    pub(super) fn stop_jam(&mut self) -> bool {
        let Some(jam) = self.jam.take() else {
            return false;
        };
        jam.stopped.store(true, Ordering::Release);
        self.jam_generation += 1;
        self.update(|status| status.turns.retain(|turn| turn.kind == Activity::Answering));
        true
    }

    pub(super) fn set_jam(&mut self, on: bool, expected: Option<(u64, u64)>) {
        let view = self.conductor.view();
        if expected.is_some_and(|(epoch, generation)| {
            epoch != self.epoch || epoch != view.epoch() || generation != self.jam_generation
        }) {
            return;
        }
        if !on {
            if self.stop_jam() {
                self.say(vec![note("The jam stopped.")]);
            }
            return;
        }
        if self.jam.is_some() {
            return;
        }
        if (self.models)(Role::Producer, PRODUCER).mock {
            self.say(vec![note(
                "The jam needs a real model: the mock cannot plan or play.",
            )]);
            return;
        }
        let tempo = view.session.project.tempo;
        let (playing, tick) = self.conductor.clock();
        let stopped = Arc::new(AtomicBool::new(false));
        if !playing {
            self.conductor.submit_stoppable(
                Transaction {
                    author: Author::Agent(PRODUCER.into()),
                    label: format!("{PRODUCER}: start the jam"),
                    at: At::Now,
                    cmds: vec![Command::Play],
                },
                Vec::new(),
                view.epoch(),
                stopped.clone(),
            );
        }
        let bars = view.bars(tick);
        let at = if playing { tick.max(0.0) as u64 } else { 0 };
        let start = bars.bar_of(at) as u32;
        let state = JamState {
            section_start: start,
            section_bars: section_bars(self.heat, tempo.bpm, quarters(&view, start)),
            ..JamState::default()
        };
        self.jam_generation += 1;
        self.jam = Some(Jam {
            epoch: view.epoch(),
            stopped,
            current_scene: jam::starting_scene(&view, tick),
            due: Arc::new(AtomicU32::new(state.switch_bar())),
            state,
            ..Jam::default()
        });
        self.last_failure = None;
        self.say(vec![note("The jam started.")]);
    }

    /// One step of the jam: ask the schedule what should start now, and do it.
    pub(super) fn play(&mut self) {
        let Some((directives, clock, view)) = self.decide() else {
            return;
        };
        for directive in directives {
            self.carry_out(directive, &clock, &view);
        }
    }

    /// What the schedule says should start now, and the view it decided on.
    pub(super) fn decide(&self) -> Option<(Vec<Directive>, JamClock, Arc<conductor::View>)> {
        let jam = self.jam.as_ref()?;
        let (playing, tick) = self.conductor.clock();
        if !playing {
            return None;
        }
        let view = self.conductor.view();
        let project = &view.session.project;
        let tempo = project.tempo;
        let bars = view.bars(tick);
        let at = tick.max(0.0) as u64;
        let clock = JamClock {
            bar: bars.bar_of(at) as u32,
            bpm: tempo.bpm,
        };
        let guards = Guards {
            affordable: within_budget(
                config::get().budget_usd,
                session_spent_usd() + jam::SECTION_RESERVE_USD,
            ),
            failures: jam.failures,
            since_failure: self.last_failure.map_or(Duration::MAX, |at| at.elapsed()),
        };
        let players = jam::band(project);
        // A prompt turn keeps the Producer from planning at the same time.
        let mut state = jam.state.clone();
        if self.memory.is_none() {
            state.in_flight.push((PRODUCER.into(), Work::Plan));
        }
        let directives = schedule(&clock, &state, self.heat, &players, &guards);
        Some((directives, clock, view))
    }

    pub(super) fn event(&mut self, event: Event) {
        if let Some(jam) = self.jam.as_mut() {
            let launched = matches!(event, Event::Launched { .. });
            jam.state = schedule::after(std::mem::take(&mut jam.state), event);
            let switch = jam.state.switch_bar();
            if launched {
                jam.due = Arc::new(AtomicU32::new(switch));
                // A late worker still belongs to the old section, even if the next plan repeats it.
                self.update(|s| s.turns.retain(|turn| turn.kind != Activity::Composing));
            } else {
                jam.update_due();
            }
        }
    }

    pub(super) fn carry_out(
        &mut self,
        directive: Directive,
        clock: &JamClock,
        view: &conductor::View,
    ) {
        let Some(jam) = self.jam.as_ref() else { return };
        // A directive belongs to the project and run that scheduled it.
        if jam.epoch != view.epoch() {
            return;
        }
        let epoch = jam.epoch;
        let is_turn = matches!(
            directive,
            Directive::Plan | Directive::Compose { .. } | Directive::Touch { .. }
        );
        if is_turn && self.turns >= MAX_TURNS {
            return;
        }
        let conductor = self.conductor.clone();
        let generation = self.jam_generation;
        let cancel = jam.stopped.clone();
        let (plugins, outside) = (plugins(&self.registry), self.outside.clone());
        let session = view.session.clone();
        match directive {
            Directive::Plan => {
                let mut model = (self.models)(Role::Producer, PRODUCER);
                let next = quarters(view, jam.state.switch_bar());
                let bars = section_bars(self.heat, clock.bpm, next);
                let opening = jam::plan_opening(&session, self.heat, bars) + &self.edits(PRODUCER);
                self.event(Event::Started {
                    agent: PRODUCER.into(),
                    work: Work::Plan,
                });
                let progress = self.update(|s| s.begin(PRODUCER, Activity::Planning));
                self.start(move || {
                    let job = Job {
                        agent: PRODUCER,
                        progress: &progress,
                        scope: Scope::Producer,
                        limits: Limits::PRODUCER,
                        at: At::Now,
                        label: format!("{PRODUCER}: plan the next section"),
                        scene: None,
                        say: false,
                        epoch: Some(epoch),
                        due: None,
                    };
                    let backend = model.backend.as_mut();
                    Finished::Plan(
                        generation,
                        take_turn(
                            backend, &conductor, &plugins, &outside, &job, opening, &cancel,
                        ),
                    )
                });
            }
            Directive::Compose { player } => {
                let (Some(scene), Some(brief)) = (jam.next_scene, jam.briefs.get(&player)) else {
                    return;
                };
                let due = Due {
                    switch: jam.due.clone(),
                    before: 0,
                };
                // Too late for this section: an extension or the next plan asks again.
                if due.too_near(&conductor) {
                    return;
                }
                let style = session
                    .project
                    .styles
                    .get(&player)
                    .cloned()
                    .unwrap_or_default();
                let opening = jam::compose_opening(&session, &player, &style, scene, brief)
                    + &self.edits(&player);
                let mut model = (self.models)(Role::Player, &player);
                self.event(Event::Started {
                    agent: player.clone(),
                    work: Work::Compose,
                });
                let progress = self.update(|s| s.begin(&player, Activity::Composing));
                self.start(move || {
                    let job = Job {
                        agent: &player,
                        progress: &progress,
                        scope: Scope::Player,
                        limits: Limits::PLAYER,
                        at: At::Now,
                        label: format!("{player}: a part for the next section"),
                        scene: Some(scene),
                        say: false,
                        epoch: Some(epoch),
                        due: Some(due),
                    };
                    let backend = model.backend.as_mut();
                    let outcome = take_turn(
                        backend, &conductor, &plugins, &outside, &job, opening, &cancel,
                    );
                    Finished::Compose(generation, player, outcome)
                });
            }
            Directive::Touch { player } => {
                let due = Due {
                    switch: jam.due.clone(),
                    before: schedule::TOUCH_CLEARANCE,
                };
                if due.too_near(&conductor) {
                    return;
                }
                let style = session
                    .project
                    .styles
                    .get(&player)
                    .cloned()
                    .unwrap_or_default();
                let opening = jam::touch_opening(&session, &player, &style) + &self.edits(&player);
                let mut model = (self.models)(Role::Player, &player);
                self.event(Event::Started {
                    agent: player.clone(),
                    work: Work::Touch,
                });
                let progress = self.update(|s| s.begin(&player, Activity::Touching));
                self.start(move || {
                    let job = Job {
                        agent: &player,
                        progress: &progress,
                        scope: Scope::Player,
                        limits: Limits::TOUCH,
                        at: At::NextBar,
                        label: format!("{player}: a touch"),
                        scene: None,
                        say: false,
                        epoch: Some(epoch),
                        due: Some(due),
                    };
                    let backend = model.backend.as_mut();
                    let outcome = take_turn(
                        backend, &conductor, &plugins, &outside, &job, opening, &cancel,
                    );
                    Finished::Touch(generation, player, outcome)
                });
            }
            Directive::Launch { at_bar } => {
                let bars = section_bars(self.heat, clock.bpm, quarters(view, at_bar));
                let scene = jam
                    .next_scene
                    .and_then(|id| session.project.scene(id))
                    .filter(|scene| !scene.clips.is_empty());
                // Planned, but nobody wrote anything: the section just goes on.
                if let Some(scene) = scene {
                    let landed = self.conductor.submit_stoppable(
                        jam::launch(scene.id, &scene.name, bars),
                        Vec::new(),
                        epoch,
                        cancel.clone(),
                    );
                    let landing = Arc::new(std::sync::OnceLock::new());
                    if let Some(jam) = self.jam.as_mut() {
                        jam.launching = Some(jam::Launch {
                            scene: scene.id,
                            start_bar: jam.state.section_start,
                            bar: at_bar,
                            owed: jam.owed().to_vec(),
                            landing: landing.clone(),
                        });
                    }
                    let status = self.status.clone();
                    // The switch lands up to a bar from now; say so if it is refused.
                    std::thread::spawn(move || {
                        let result = landed
                            .recv_timeout(COMMIT_WAIT)
                            .map_err(|why| why.to_string())
                            .and_then(|done| done.map_err(|why| why.to_string()));
                        let _ = landing.set(
                            result
                                .as_ref()
                                .ok()
                                .map(|done| done.landing_bar.unwrap_or(0)),
                        );
                        if let Err(why) = result
                            && !cancel.load(Ordering::Acquire)
                        {
                            let line = note(format!("The next section did not start: {why}."));
                            status
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .lines
                                .push(line);
                        }
                    });
                }
                if let Some(jam) = self.jam.as_mut() {
                    jam.next_scene = None;
                    jam.briefs.clear();
                }
                self.event(Event::Launched { at_bar, bars });
            }
            Directive::Extend { bars } => self.event(Event::Extended { bars }),
            Directive::Stop => {
                self.stop_jam();
                self.say(vec![note(
                    "The jam stopped: the session's spending limit is reached.",
                )]);
            }
        }
    }

    pub(super) fn failed(&mut self) {
        if let Some(jam) = self.jam.as_mut() {
            jam.failures += 1;
        }
        self.last_failure = Some(Instant::now());
    }

    pub(super) fn succeeded(&mut self) {
        if let Some(jam) = self.jam.as_mut() {
            jam.failures = 0;
        }
    }
}

/// The length in quarter notes of each bar (from 0) of a section that
/// starts on bar `start` (from 0), as the clock counts bars.
fn quarters(view: &conductor::View, start: u32) -> impl Fn(u32) -> f64 + '_ {
    // A section's bars count as they sound once what is prepared lands.
    let bars = view.bars(f64::INFINITY);
    move |bar| {
        let bar = u64::from(start) + u64::from(bar);
        bars.ticks_per_bar(bar) as f64 / f64::from(crate::model::PPQ)
    }
}
