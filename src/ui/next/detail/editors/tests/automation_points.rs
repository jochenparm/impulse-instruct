use super::*;
use crate::model::{AutoPoint, ParamTarget};

const fn point(tick: u32, value: f64) -> AutoPoint {
    AutoPoint { tick, value }
}

const FIRST: AutoPoint = point(120, 0.25);
const SECOND: AutoPoint = point(360, 0.75);

fn write_lane(h: &Handle, points: [AutoPoint; 2]) {
    transact(
        h,
        vec![Command::SetAutomation {
            clip: ClipId(1),
            target: ParamTarget {
                insert: None,
                id: 7,
            },
            points: points.into(),
            allow_tail: false,
        }],
    );
}

fn editor(h: &Handle) -> impl FnMut(&View, Vec<Event>) -> probe::Snapshot {
    write_lane(h, [FIRST, SECOND]);
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors {
        mode: Mode::Automation,
        ..Default::default()
    };
    move |seen, events| frame(&ctx, &mut editors, h, seen, events)
}

fn hold(
    control: &str,
    move_to: Option<u32>,
    repaint: bool,
    intervene: impl FnOnce(&Handle),
) -> Vec<AutoPoint> {
    let (h, _ports) = setup();
    let mut show = editor(&h);
    let initial = h.view();
    let mut tree = show(&initial, vec![]);
    if let Some(to) = move_to {
        let tick = center(&tree, "clip.1.automation.point.tick");
        show(&initial, click(tick));
        show(&initial, vec![]);
        show(&initial, vec![Event::Text(to.to_string())]);
        show(
            &initial,
            vec![Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        tree = show(&initial, vec![]);
    }
    let at = center(&tree, &format!("clip.1.automation.point.{control}"));
    show(&initial, vec![Event::PointerMoved(at), pointer(at, true)]);
    intervene(&h);
    let current = h.view();
    let seen = if repaint { &current } else { &initial };
    show(seen, vec![]);
    show(seen, vec![pointer(at, false)]);
    transact(&h, vec![Command::Stop]); // Drain the edit, if any.
    let view = h.view();
    let (_, clip) = view.session.project.clip(ClipId(1)).unwrap();
    clip.automation[0].points.clone()
}

#[test]
fn applying_the_old_value_cannot_undo_a_concurrent_point_edit() {
    let lane = [point(120, 0.5), SECOND];
    assert_eq!(hold("apply", None, true, |h| write_lane(h, lane)), lane);
}

#[test]
fn applying_a_move_cannot_retarget_a_shortened_clip() {
    for repaint in [true, false] {
        let points = hold("apply", Some(4800), repaint, |h| {
            transact(
                h,
                vec![Command::SetClipLength {
                    clip: ClipId(1),
                    len: 3840,
                }],
            );
        });
        assert_eq!(points, [FIRST, SECOND]);
    }
}

#[test]
fn removing_a_point_checks_its_value_before_and_after_repaint() {
    let lane = [point(120, 0.5), SECOND];
    for repaint in [false, true] {
        assert_eq!(hold("remove", None, repaint, |h| write_lane(h, lane)), lane);
    }
}

#[test]
fn a_repainted_change_elsewhere_preserves_the_draft_and_both_edits() {
    let other = point(360, 0.5);
    let update = |h: &Handle| write_lane(h, [FIRST, other]);
    assert_eq!(hold("remove", None, true, update), [other]);
    assert_eq!(
        hold("apply", Some(4800), true, update),
        [other, point(4800, FIRST.value)]
    );
}

#[test]
fn a_replacement_point_cannot_inherit_a_picker_press() {
    let (h, _ports) = setup();
    let mut draw = editor(&h);
    let mut show = |events| draw(&h.view(), events);
    let open = center(&show(vec![]), "clip.1.automation.point.select");
    show(click(open));
    show(vec![]);
    let at = center(&show(vec![]), "clip.1.automation.point.select.360");
    show(vec![Event::PointerMoved(at), pointer(at, true)]);
    write_lane(&h, [FIRST, point(720, 0.75)]);
    show(vec![]);
    show(vec![pointer(at, false)]);
    let tree = show(vec![]);
    let selected = |tick| node(&tree, &format!("clip.1.automation.point.{tick}")).toggled;
    assert_eq!(selected(120), Some(true));
    assert_eq!(selected(720), Some(false));
}
