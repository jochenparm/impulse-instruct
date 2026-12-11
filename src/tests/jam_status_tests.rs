use super::*;

#[test]
fn a_partial_launch_stays_next_until_its_confirmed_bar() {
    let (a, b) = (SceneId(1), SceneId(2));
    let project = Project::default();
    let bar = u64::from(project.tempo.bar_ticks());
    let landing = Arc::new(OnceLock::new());
    let mut jam = Jam {
        current_scene: Some(a),
        launching: Some(Launch {
            scene: b,
            bar: 8,
            owed: vec!["Bassist".into()],
            landing: landing.clone(),
        }),
        ..Jam::default()
    };
    let requested = jam.sections(&project, true, (7 * bar) as f64);
    assert_eq!(requested.current, Some(a));
    assert_eq!(requested.next, Some(b));
    assert_eq!(requested.owed, ["Bassist"]);
    assert_eq!(requested.switch_bar, 8);

    // The conductor received the launch too late for bar 8.
    landing.set(Some(9 * bar)).unwrap();
    let accepted = jam.sections(&project, true, (8 * bar) as f64);
    assert_eq!(accepted.switch_bar, 9);
    assert_eq!(accepted.current, Some(a));
    assert_eq!(accepted.next, Some(b));
    assert_eq!(accepted.owed, ["Bassist"]);
    let playing = jam.sections(&project, true, (9 * bar) as f64);
    assert_eq!(playing.current, Some(b));
    assert_eq!(playing.next, None);
    assert!(playing.owed.is_empty());
}

#[test]
fn a_refused_launch_keeps_the_current_section_and_reveals_the_new_plan() {
    let project = Project::default();
    let mut jam = Jam {
        current_scene: Some(SceneId(1)),
        next_scene: Some(SceneId(3)),
        launching: Some(Launch {
            scene: SceneId(2),
            bar: 8,
            owed: Vec::new(),
            landing: Arc::new(OnceLock::from(None)),
        }),
        state: JamState {
            section_start: 8,
            section_bars: 16,
            next: Next::Planned {
                owed: vec!["Drummer".into()],
            },
            ..JamState::default()
        },
        ..Jam::default()
    };
    let sections = jam.sections(&project, true, 0.0);
    assert_eq!(sections.current, Some(SceneId(1)));
    assert_eq!(sections.next, Some(SceneId(3)));
    assert_eq!(sections.switch_bar, 24);
    assert_eq!(sections.owed, ["Drummer"]);
    assert!(jam.launching.is_none());
}

#[test]
fn finishing_a_newer_turn_reveals_any_older_one_still_running() {
    use crate::agent::{Activity, Status};

    let mut status = Status::default();
    let plan = status.begin(PRODUCER, Activity::Planning);
    let answer = status.begin(PRODUCER, Activity::Answering);
    assert_eq!(status.activity(PRODUCER), Activity::Answering);
    drop(answer);
    assert_eq!(status.activity(PRODUCER), Activity::Planning);
    drop(plan);
    assert_eq!(status.activity(PRODUCER), Activity::Idle);
}
