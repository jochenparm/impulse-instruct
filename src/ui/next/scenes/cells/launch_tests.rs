use super::*;
use crate::{
    command::Session,
    conductor,
    ui::next::screen_tests::{Screen, press, release},
};
use egui::{Event, Pos2};
use serde_json::{Value, json};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);
const TRACK: TrackId = TrackId(0);
const SCENE: SceneId = SceneId(1);
const PULSE: ClipId = ClipId(2);

fn transaction(label: &str, cmds: Value) -> Transaction {
    Transaction {
        label: label.into(),
        author: Author::User,
        at: At::Now,
        cmds: serde_json::from_value(cmds).unwrap(),
    }
}

fn add_to_cell(name: &str, id: ClipId) -> Transaction {
    transaction(
        name,
        json!([
            {"cmd":"add_clip","track":TRACK.0,"name":name,"launch":false},
            {"cmd":"set_scene_clip","scene":SCENE.0,"track":TRACK.0,"clip":id.0}
        ]),
    )
}

struct Grid {
    handle: Handle,
    _clock: conductor::ClockPorts,
    screen: Screen,
    cache: Cache,
}

impl Grid {
    fn new() -> Self {
        let (handle, clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        let handle = handle.in_epoch(handle.view().epoch());
        let grid = Self {
            handle,
            _clock: clock,
            screen: Screen::new(vec2(400., 300.)),
            cache: Cache::default(),
        };
        grid.apply(transaction(
            "Set up",
            json!([
                {"cmd":"add_track","name":"Keys"}, {"cmd":"add_scene","name":"Verse"}
            ]),
        ));
        grid.apply(add_to_cell("Pulse", PULSE));
        grid
    }

    fn apply(&self, tx: Transaction) {
        self.handle.submit(tx).recv_timeout(WAIT).unwrap().unwrap();
    }

    fn paint(&mut self, view: &Arc<View>, events: Vec<Event>, label: &str) -> Pos2 {
        let project = view.project_at(0.0);
        let frame = Frame {
            view,
            project,
            tick: 0,
            playing: false,
            slot: None,
            sections: None,
            section_at: None,
            queued_at: None,
            handle: &self.handle,
            at: At::NextBar,
            created: Default::default(),
        };
        self.cache.refresh(view, project);
        let controls = self.screen.frame(events, |ui| {
            draw(
                ui,
                Rect::from_min_size(pos2(40., 40.), vec2(180., 64.)),
                project.scene(SCENE).unwrap(),
                project.track(TRACK).unwrap(),
                &frame,
                &mut self.cache,
                &EditSelection::default(),
            );
        });
        let launch = &controls["scenes.cell.1.0.launch"];
        assert_eq!(launch.label.as_deref(), Some(label));
        launch.rect.center()
    }

    fn press_launch(&mut self, label: &str) -> Pos2 {
        let view = self.handle.view();
        let pos = self.paint(&view, vec![], label);
        self.paint(&view, press(pos), label);
        pos
    }

    fn assert_transport(&self, expected: Option<ClipId>) {
        // Wait for all prior UI requests, including a refused Launch.
        assert_eq!(
            self.handle.go_to(u64::MAX).recv_timeout(WAIT).unwrap(),
            None
        );
        let view = self.handle.view();
        assert_eq!(view.session.perf.playing, expected.is_some());
        assert_eq!(
            view.session.perf.active.get(&TRACK).map(|a| a.clip),
            expected
        );
    }
}

#[test]
fn held_group_launch_does_not_transfer_to_a_new_scene_with_the_same_clips() {
    let grid = Grid::new();
    grid.apply(transaction(
        "Group",
        json!([{"cmd":"group_tracks","tracks":[TRACK.0],"name":"Keys"}]),
    ));
    let id = grid.handle.view().session.project.next_id;
    let add_scene = || {
        grid.apply(transaction(
            "Scene",
            json!([
                {"cmd":"add_scene","name":"Hook"},
                {"cmd":"set_scene_clip","scene":id,"track":TRACK.0,"clip":PULSE.0}
            ]),
        ))
    };
    let rect = Rect::from_min_size(pos2(40., 40.), vec2(180., 64.));
    let paint = |events| {
        let view = grid.handle.view();
        let project = view.project_at(0.);
        let frame = Frame {
            view: &view,
            project,
            tick: 0,
            playing: false,
            slot: None,
            sections: None,
            section_at: None,
            queued_at: None,
            handle: &grid.handle,
            at: At::NextBar,
            created: Default::default(),
        };
        grid.screen.frame(events, |ui| {
            group(
                ui,
                rect,
                project.scene(SceneId(id)).unwrap(),
                &project.tracks[0],
                &frame,
                &project.tracks[1..],
            );
        });
    };
    add_scene();
    paint(vec![]);
    paint(press(rect.center()));
    assert_eq!(
        grid.handle.undo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("Scene")
    );
    add_scene();
    paint(release(rect.center()));
    grid.assert_transport(None);
    paint(press(rect.center()));
    paint(release(rect.center()));
    grid.assert_transport(Some(PULSE));
}

#[test]
fn held_launch_refuses_a_recreated_clip_and_a_fresh_press_launches_it() {
    let mut grid = Grid::new();
    let pos = grid.press_launch("Launch Pulse");
    let original = grid.handle.view();
    assert_eq!(
        grid.handle.undo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("Pulse")
    );
    grid.apply(add_to_cell("Answer", PULSE));
    let replacement = grid.handle.view();
    assert!(
        !original
            .session
            .project
            .clip(PULSE)
            .unwrap()
            .1
            .same_instance(replacement.session.project.clip(PULSE).unwrap().1)
    );
    assert_eq!(grid.paint(&replacement, vec![], "Launch Answer"), pos);
    grid.paint(&replacement, release(pos), "Launch Answer");
    grid.assert_transport(None);

    let pos = grid.press_launch("Launch Answer");
    grid.paint(&replacement, release(pos), "Launch Answer");
    grid.assert_transport(Some(PULSE));
}

#[test]
fn held_launch_survives_an_edit_to_the_same_clip() {
    let mut grid = Grid::new();
    let pos = grid.press_launch("Launch Pulse");
    grid.apply(transaction(
        "Rename",
        json!([
            {"cmd":"rename_clip","clip":PULSE.0,"name":"Renamed"}
        ]),
    ));
    grid.paint(&grid.handle.view(), release(pos), "Launch Renamed");
    grid.assert_transport(Some(PULSE));
}

#[test]
fn launch_rechecks_the_scene_assignment_when_the_conductor_receives_it() {
    let mut grid = Grid::new();
    let pos = grid.press_launch("Launch Pulse");
    let pressed = grid.handle.view();
    let answer = ClipId(pressed.session.project.next_id);
    let (entered, waiting) = crossbeam_channel::bounded(1);
    let (resume, permit) = crossbeam_channel::bounded(1);
    let writer = grid.handle.submit_checked(
        pressed.epoch(),
        add_to_cell("Answer", answer),
        "fixture reassignment",
        move |_| {
            entered.send(()).unwrap();
            permit.recv_timeout(WAIT).is_ok()
        },
    );
    waiting.recv_timeout(WAIT).unwrap();
    // The writer is ahead of Launch in the queue, but the release frame still shows Pulse.
    grid.paint(&pressed, release(pos), "Launch Pulse");
    resume.send(()).unwrap();
    writer.recv_timeout(WAIT).unwrap().unwrap();
    let reassigned = grid.handle.view();
    assert_eq!(
        reassigned.session.project.scene(SCENE).unwrap().clips[&TRACK],
        answer
    );
    grid.assert_transport(None);

    let pos = grid.press_launch("Launch Answer");
    grid.paint(&reassigned, release(pos), "Launch Answer");
    grid.assert_transport(Some(answer));
}
