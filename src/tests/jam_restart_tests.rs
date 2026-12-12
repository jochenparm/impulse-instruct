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

    fn completed(&self) -> Finished {
        self.finished.recv_timeout(WAIT).expect("worker completion")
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

#[test]
fn a_landed_part_keeps_its_sound_once_after_stop() {
    let mut band = Band::new();
    let home = std::env::temp_dir().join(format!("km-landed-part-{}", std::process::id()));
    std::fs::create_dir(&home).unwrap();
    band.leader.outside.home = home.clone();
    band.leader.outside.state = Arc::new(|_, _| Ok(b"drums".to_vec()));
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
    assert_eq!(
        band.leader.sound_jobs.get(&TrackId(0)).map(VecDeque::len),
        Some(0),
        "expected a single save"
    );
    let saved = band.completed();
    band.deliver(saved);
    assert!(band.leader.sound_jobs.is_empty());
    assert_eq!(
        sounds::Sounds::at(&home).source("backbeat"),
        Ok(sounds::Source::State(b"drums".to_vec()))
    );
    std::fs::remove_dir_all(&home).unwrap();
}
