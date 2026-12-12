use super::*;
use crate::agent::Model;
use crate::command::Command;
use crate::conductor::Anchor;
use crate::llm::backend::BackendError;
use crate::llm::chat::{ChatBackend, Reply, Request};
use crate::llm::mock::{calls, says};
use crossbeam_channel::bounded;

// The first model round waits for the test to supply a tool call. All later
// rounds finish immediately. A worker can thus answer before or after Stop.
struct FirstReply(Sender<Sender<Reply>>);

impl ChatBackend for FirstReply {
    fn round(&mut self, request: &Request<'_>) -> Result<Reply, BackendError> {
        if request.items.len() == 1 {
            let (send, receive) = bounded(1);
            if self.0.send(send).is_ok()
                && let Ok(reply) = receive.recv()
            {
                return Ok(reply);
            }
        }
        Ok(says("Done."))
    }
}

const A: SceneId = SceneId(5);
const B: SceneId = SceneId(6);

struct Band {
    leader: Leader,
    replies: Receiver<Sender<Reply>>,
    finished: Receiver<Finished>,
}

impl Band {
    fn new() -> Self {
        let conductor = spawn(Session::default(), Box::new(|_| true)).0;
        let mut setup = band();
        for name in ["First plan", "Second plan"] {
            setup.cmds.push(Command::AddScene { name: name.into() });
        }
        conductor.submit(setup).recv_timeout(WAIT).unwrap().unwrap();
        let (send, replies) = unbounded();
        let models = Arc::new(move |_: Role, _: &str| Model {
            backend: Box::new(FirstReply(send.clone())),
            name: "script".into(),
            note: None,
            mock: false,
        });
        let (done, finished) = unbounded();
        let mut leader = Leader::new(
            conductor,
            Registry::default(),
            models,
            Outside::new(None, "/nonexistent".into()).without_provider(),
            Arc::new(Mutex::new(Status::default())),
            done,
        );
        Self::at_bar(&leader, 0);
        leader.set_jam(true, None);
        Self {
            leader,
            replies,
            finished,
        }
    }

    fn at_bar(leader: &Leader, bar: u32) {
        let tick = f64::from(bar) * BAR + 10.0;
        let clock = &leader.conductor.shared().clock;
        clock.set(true, tick);
        clock.set_anchor(Anchor {
            at: Instant::now(),
            tick,
            rate: 1920.0,
            end: None,
        });
    }

    fn restart(&mut self) {
        self.leader.set_jam(false, None);
        self.leader.set_jam(true, None);
        assert_eq!(self.jam().state.section_start, 0);
    }

    fn jam(&self) -> &Jam {
        self.leader.jam.as_ref().unwrap()
    }

    fn hold(&mut self) {
        self.leader
            .jam
            .as_mut()
            .unwrap()
            .adjust(0, 0, jam::Adjustment::Hold(true));
        assert!(self.jam().state.held);
    }

    fn submit(&self, cmds: Vec<Command>) {
        let tx = Transaction {
            author: Author::User,
            label: "test setup".into(),
            at: At::Now,
            cmds,
        };
        self.leader
            .conductor
            .submit(tx)
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
    }

    fn next_worker(&mut self) -> Sender<Reply> {
        self.leader.play();
        self.replies
            .recv_timeout(WAIT)
            .expect("model's first round")
    }

    fn completed(&mut self) -> Finished {
        if self.leader.turns > 1 {
            // Restart tests deliberately leave another worker blocked on its reply.
            return self.finished.recv_timeout(WAIT).expect("overlapping turns");
        }
        assert_eq!(self.leader.turns, 1);
        // Leave the only sender with the worker. Wait for its result even on a
        // slow sound save, and fail on disconnect if it exits without sending.
        let (done, next) = unbounded();
        self.leader.done = done;
        std::mem::replace(&mut self.finished, next)
            .recv()
            .expect("worker exited without completing")
    }

    fn deliver(&mut self, done: Finished) {
        self.leader.turns -= 1;
        self.leader.finish(done);
    }

    fn answer(&mut self, model: Sender<Reply>, reply: Reply) {
        model.send(reply).unwrap();
        let done = self.completed();
        self.deliver(done);
    }
}

fn plan(scene: SceneId) -> Reply {
    calls(&[
        (
            "set_tempo",
            json!({ "bpm": if scene == A { 97 } else { 113 } }),
        ),
        (
            "plan_section",
            json!({
                "scene": scene.0, "briefs": [{ "player": "Drummer", "task": "Backbeat." }]
            }),
        ),
    ])
}

fn part() -> (&'static str, serde_json::Value) {
    (
        "write_part",
        json!({
            "track": 0, "name": "Backbeat", "bars": 1,
            "notes": [{ "start": 0, "len": 480, "pitch": 38 }]
        }),
    )
}

#[test]
fn old_producer_completion_leaves_the_new_jam_planning() {
    // Even an already successful A reply may be waiting in the leader's inbox
    // when B starts. Cancellation of an active worker alone cannot fence it.
    for already_finished in [true, false] {
        let mut band = Band::new();
        let old_model = band.next_worker();
        let ready = already_finished.then(|| {
            old_model.send(plan(A)).unwrap();
            band.completed()
        });
        let rev_before_restart = band.leader.conductor.view().session.project.rev;
        band.restart();
        let new_model = band.next_worker();
        let old = ready.unwrap_or_else(|| {
            old_model.send(plan(A)).unwrap();
            band.completed()
        });
        band.deliver(old);
        assert_eq!(
            band.leader.conductor.view().session.project.rev,
            rev_before_restart
        );
        assert_eq!(band.jam().next_scene, None);
        assert_eq!(band.jam().state.in_flight, [(PRODUCER.into(), Work::Plan)]);
        band.answer(new_model, plan(B));
        assert_eq!(band.jam().next_scene, Some(B));
        assert_eq!(
            band.leader.conductor.view().session.project.tempo.bpm,
            113.0
        );
    }
}

#[test]
fn old_player_reply_preserves_the_new_part_even_after_hold() {
    for held in [true, false] {
        let mut band = Band::new();
        let old_plan = band.next_worker();
        band.answer(old_plan, plan(A));
        let old_model = band.next_worker();
        let old_switch = band.jam().state.switch_bar();
        if held {
            band.hold();
        }

        band.restart();
        let new_plan = band.next_worker();
        band.answer(new_plan, plan(B));
        let new_model = band.next_worker();
        band.hold();
        Band::at_bar(&band.leader, old_switch + 1);
        let before = band.leader.conductor.view().session.project.rev;
        band.answer(old_model, calls(&[part()]));
        let after = band.leader.conductor.view();
        assert_eq!(after.session.project.rev, before, "stopped jam held={held}");
        assert!(after.session.project.scene(A).unwrap().clips.is_empty());
        assert_eq!(
            band.jam().state.in_flight,
            [("Drummer".into(), Work::Compose)]
        );
        assert_eq!(band.jam().failures, 0);

        band.answer(new_model, calls(&[part()]));
        let after = band.leader.conductor.view();
        assert!(
            after
                .session
                .project
                .scene(B)
                .unwrap()
                .clips
                .contains_key(&TrackId(0))
        );
        assert_eq!(band.jam().state.next, Next::Ready);
    }
}

#[test]
fn a_landed_plan_releases_the_dismissed_player_only_in_its_project() {
    for replaced in [false, true] {
        let mut band = Band::new();
        let model = band.next_worker();
        model
            .send(calls(&[
                ("set_tempo", json!({ "bpm": 97 })),
                ("dismiss_player", json!({ "name": "Drummer" })),
                ("plan_section", json!({ "scene": A.0, "briefs": [] })),
            ]))
            .unwrap();
        let done = band.completed();
        assert_eq!(band.leader.conductor.view().session.project.tempo.bpm, 97.0);
        band.restart();
        if replaced {
            open_other(&band.leader.conductor);
        }
        band.deliver(done);
        band.submit(Vec::new()); // Wait for the release on the conductor queue.
        let view = band.leader.conductor.view();
        assert_eq!(
            view.session.project.tracks[0].owner.as_deref(),
            replaced.then_some("Drummer")
        );
        assert_eq!(band.jam().next_scene, None);
    }
}

fn stop_after_part_lands(band: &mut Band) {
    band.submit(vec![Command::SetInstrument {
        track: TrackId(0),
        plugin: Some("clap:drums".into()),
    }]);
    let planner = band.next_worker();
    band.answer(planner, plan(A));
    let player = band.next_worker();
    player
        .send(calls(&[
            part(),
            (
                "save_sound",
                json!({ "track": 0, "name": "Backbeat", "role": "drums", "tags": [] }),
            ),
        ]))
        .unwrap();
    let done = band.completed();
    let view = band.leader.conductor.view();
    assert!(
        view.session
            .project
            .scene(A)
            .unwrap()
            .clips
            .contains_key(&TrackId(0))
    );
    band.leader.set_jam(false, None);
    band.deliver(done);
}

#[test]
fn a_landed_dismissal_preserves_a_rehired_player() {
    for rehired_index in [0, 1] {
        let mut band = Band::new();
        let conductor = band.leader.conductor.clone();
        band.submit(vec![
            Command::AddTrack {
                name: "Percussion".into(),
                role: None,
            },
            Command::SetStyle {
                player: "Drummer".into(),
                style: Some("Brushes".into()),
            },
        ]);
        let track = conductor.view().session.project.tracks[rehired_index].id;
        let planner = band.next_worker();
        planner
            .send(calls(&[
                ("set_tempo", json!({ "bpm": 97 })),
                ("dismiss_player", json!({ "name": "Drummer" })),
                ("plan_section", json!({ "scene": A.0, "briefs": [] })),
            ]))
            .unwrap();
        let landed = band.completed();
        assert_eq!(conductor.view().session.project.tempo.bpm, 97.0);
        band.restart();
        band.submit(
            jam::release(&conductor.view().session.project, "Drummer")
                .unwrap()
                .cmds,
        );
        band.submit(
            jam::hire(
                &conductor.view().session.project,
                "Drummer",
                &[track],
                Some("Brushes".into()),
            )
            .unwrap(),
        );
        band.deliver(landed);
        band.submit(vec![]);

        let view = conductor.view();
        assert_eq!(jam::tracks_of(&view.session.project, "Drummer"), [track]);
        assert_eq!(view.session.project.styles["Drummer"], "Brushes");
    }
}

#[test]
fn a_landed_dismissal_includes_the_assignment_its_turn_made() {
    let mut band = Band::new();
    let conductor = band.leader.conductor.clone();
    let next = conductor.view().session.project.next_id;
    let planner = band.next_worker();
    // The staged track's id moves when the turn is replayed.
    band.submit(vec![Command::AddTrack {
        name: "User track".into(),
        role: None,
    }]);
    planner
        .send(calls(&[
            ("add_track", json!({ "name": "Percussion" })),
            ("set_owner", json!({ "track": next, "owner": "Drummer" })),
            ("dismiss_player", json!({ "name": "Drummer" })),
            ("plan_section", json!({ "scene": A.0, "briefs": [] })),
        ]))
        .unwrap();
    let landed = band.completed();
    let percussion = TrackId(next + 1);
    assert_eq!(
        jam::tracks_of(&conductor.view().session.project, "Drummer"),
        [TrackId(0), percussion]
    );
    band.restart();
    band.submit(vec![Command::SetOwner {
        track: TrackId(next),
        owner: Some("Bassist".into()),
    }]);
    band.deliver(landed);
    band.submit(vec![]);
    let view = conductor.view();
    assert!(jam::tracks_of(&view.session.project, "Drummer").is_empty());
    assert_eq!(
        jam::tracks_of(&view.session.project, "Bassist"),
        [TrackId(next)]
    );
}

#[test]
fn a_landed_part_keeps_its_sound_once_after_stop() {
    let mut band = Band::new();
    let home = std::env::temp_dir().join(format!("km-landed-part-{}", std::process::id()));
    std::fs::create_dir(&home).unwrap();
    band.leader.outside.home = home.clone();
    band.leader.outside.state = Arc::new(|_, _, _| Ok(b"drums".to_vec()));
    stop_after_part_lands(&mut band);
    assert_eq!(
        band.leader.sound_jobs.get(&TrackId(0)).map(VecDeque::len),
        Some(0),
        "expected a single save"
    );
    let saved = band.completed();
    assert!(matches!(saved, Finished::Sound(TrackId(0), _)));
    band.deliver(saved);
    assert!(band.leader.sound_jobs.is_empty());
    assert_eq!(
        sounds::Sounds::at(&home).source("backbeat"),
        Ok(sounds::Source::State(b"drums".to_vec()))
    );
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn replacing_the_sound_source_during_a_landed_save_leaves_the_library_untouched() {
    for open in [false, true] {
        let mut band = Band::new();
        let conductor = band.leader.conductor.clone();
        let home =
            std::env::temp_dir().join(format!("km-replaced-part-{open}-{}", std::process::id()));
        std::fs::create_dir(&home).unwrap();
        band.leader.outside.home = home.clone();
        let (entered, waiting) = bounded(1);
        let (resume, next) = bounded(1);
        band.leader.outside.state = Arc::new(move |_, _, owner| {
            assert!(owner.is_some());
            entered.send(()).unwrap();
            next.recv_timeout(WAIT).unwrap();
            Ok(b"replacement patch".to_vec())
        });
        stop_after_part_lands(&mut band);
        waiting.recv_timeout(WAIT).unwrap();
        if open {
            // Even the same model allocation can be used in a fresh epoch.
            conductor
                .open(
                    conductor.view().session.clone(),
                    Vec::new(),
                    Author::User,
                    "Open B",
                )
                .recv_timeout(WAIT)
                .unwrap();
        } else {
            band.submit(vec![
                Command::SetInstrument {
                    track: TrackId(0),
                    plugin: None,
                },
                Command::SetInstrument {
                    track: TrackId(0),
                    plugin: Some("clap:drums".into()),
                },
            ]);
        }
        resume.send(()).unwrap();
        let saved = band.completed();
        band.deliver(saved);
        assert!(sounds::Sounds::at(&home).list().is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }
}
