use super::super::clicked_target;
use super::*;
use egui::{Modifiers, PointerButton, Sense, pos2, vec2};
use std::sync::Arc;

const LAUNCH: Pos2 = pos2(20.0, 25.0);
const NEIGHBOR: Pos2 = pos2(54.0, 25.0);
const EMPTY: Pos2 = pos2(190.0, 30.0);

fn edge(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

struct Screen {
    ctx: Context,
    epoch: u64,
    launch: Id,
    launches: Vec<u8>,
    neighbors: usize,
    overlay_clicks: usize,
    status: Option<Rect>,
    reply: Option<Rect>,
    focused: bool,
}

impl Screen {
    fn new() -> Self {
        let mut screen = Self {
            ctx: Context::default(),
            epoch: 1,
            launch: Id::NULL,
            launches: Vec::new(),
            neighbors: 0,
            overlay_clicks: 0,
            status: None,
            reply: None,
            focused: true,
        };
        screen.frame(1, false, vec![]);
        screen.frame(1, false, vec![]);
        screen
    }

    fn frame(&mut self, shown: u8, overlay: bool, events: Vec<Event>) {
        for event in &events {
            if let Event::WindowFocused(focused) = event {
                self.focused = *focused;
            }
        }
        let mut out = self.ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 120.0))),
                focused: self.focused,
                events,
                ..Default::default()
            },
            |ui| {
                let press = |ui: &Ui, at: Pos2, name| {
                    ui.interact(
                        Rect::from_center_size(at, vec2(25.0, 30.0)),
                        ui.make_persistent_id(name),
                        Sense::click_and_drag(),
                    )
                };
                let shown = Arc::new(shown);
                let launch = press(ui, LAUNCH, "launch");
                self.launch = launch.id;
                if let Some(pressed) = clicked_target(&launch, self.epoch, shown.clone()) {
                    assert!(
                        !Arc::ptr_eq(&pressed, &shown),
                        "returned the release frame's target"
                    );
                    self.launches.push(*pressed);
                }
                if press(ui, NEIGHBOR, "neighbor").clicked() {
                    self.neighbors += 1;
                }
                if let Some(rect) = self.status {
                    ui.interact(rect, ui.make_persistent_id("status"), Sense::hover());
                }
                if let Some(rect) = self.reply {
                    let reply = ui.interact(
                        rect,
                        ui.make_persistent_id("reply"),
                        Sense::click_and_drag(),
                    );
                    assert!(!reply.clicked(), "press transferred to the reply");
                }
                if overlay {
                    egui::Modal::new(Id::unique("cover")).show(ui.ctx(), |ui| {
                        let shield = ui.interact(
                            Rect::EVERYTHING,
                            ui.make_persistent_id("shield"),
                            Sense::click(),
                        );
                        if shield.clicked() {
                            self.overlay_clicks += 1;
                        }
                    });
                }
            },
        );
        out.textures_delta.clear();
    }
}

#[test]
fn a_complete_click_uses_its_own_position_before_motion() {
    for (from, to, launches, neighbors) in [
        (LAUNCH, NEIGHBOR, vec![1], 0),
        (NEIGHBOR, LAUNCH, vec![], 1),
        (EMPTY, LAUNCH, vec![], 0),
    ] {
        let mut s = Screen::new();
        s.frame(
            1,
            false,
            vec![
                Event::PointerMoved(from),
                edge(from, true),
                edge(from, false),
                Event::PointerMoved(to),
            ],
        );
        assert_eq!((s.launches, s.neighbors), (launches, neighbors));
    }
}

#[test]
fn keyboard_activation_survives_the_pointer_leaving() {
    let mut s = Screen::new();
    s.ctx.memory_mut(|m| m.request_focus(s.launch));
    s.frame(
        1,
        false,
        vec![
            Event::PointerGone,
            Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert_eq!(s.launches, [1]);
}

#[test]
fn a_press_cannot_cross_projects_even_with_the_same_visible_target() {
    let mut s = Screen::new();
    s.frame(
        1,
        false,
        vec![Event::PointerMoved(LAUNCH), edge(LAUNCH, true)],
    );
    s.epoch += 1;
    s.frame(1, false, vec![edge(LAUNCH, false)]);
    assert!(s.launches.is_empty());
    s.frame(1, false, vec![edge(LAUNCH, true), edge(LAUNCH, false)]);
    assert_eq!(s.launches, [1]);
}

#[test]
fn a_held_release_and_another_click_do_not_launch_a_reassigned_clip() {
    for restore in [false, true] {
        let mut s = Screen::new();
        s.frame(
            1,
            false,
            vec![Event::PointerMoved(LAUNCH), edge(LAUNCH, true)],
        );
        s.frame(2, false, vec![]);
        let shown = if restore {
            s.frame(1, false, vec![]);
            1
        } else {
            2
        };
        s.frame(
            shown,
            false,
            vec![
                edge(LAUNCH, false),
                Event::PointerMoved(NEIGHBOR),
                edge(NEIGHBOR, true),
                edge(NEIGHBOR, false),
                Event::PointerMoved(LAUNCH),
            ],
        );
        assert!(s.launches.is_empty());
        assert_eq!(s.neighbors, 1);
        s.frame(
            shown,
            false,
            vec![
                Event::PointerMoved(LAUNCH),
                edge(LAUNCH, true),
                edge(LAUNCH, false),
            ],
        );
        assert_eq!(s.launches, vec![shown]);
    }
}

#[test]
fn a_queued_press_rejects_a_replacement_or_new_overlay() {
    for overlay in [false, true] {
        let mut s = Screen::new();
        s.ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        s.frame(
            1,
            false,
            vec![Event::PointerMoved(NEIGHBOR), edge(NEIGHBOR, true)],
        );
        let shown = if overlay { 1 } else { 2 };
        s.frame(
            shown,
            overlay,
            vec![
                edge(NEIGHBOR, false),
                Event::PointerMoved(LAUNCH),
                edge(LAUNCH, true),
                edge(LAUNCH, false),
            ],
        );
        s.frame(shown, overlay, vec![]);
        assert!(s.launches.is_empty());
        assert_eq!(s.overlay_clicks, 0);
        assert_eq!(s.neighbors, 1);
    }
}

#[test]
fn a_cancelled_held_press_does_not_activate_on_release() {
    for cancel in [
        Event::WindowFocused(false),
        Event::PointerGone,
        Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        },
    ] {
        let mut s = Screen::new();
        s.frame(
            1,
            false,
            vec![Event::PointerMoved(LAUNCH), edge(LAUNCH, true)],
        );
        s.frame(1, false, vec![cancel.clone()]);
        s.frame(
            1,
            false,
            vec![
                Event::WindowFocused(true),
                Event::PointerMoved(LAUNCH),
                edge(LAUNCH, false),
            ],
        );
        assert!(s.launches.is_empty(), "{cancel:?} activated the old press");
        s.frame(1, false, vec![edge(LAUNCH, true), edge(LAUNCH, false)]);
        assert_eq!(s.launches, vec![1]);
    }
}

#[test]
fn escape_cancels_a_held_press_but_keeps_an_earlier_completed_click() {
    for target in [LAUNCH, NEIGHBOR] {
        let first = if target == LAUNCH { EMPTY } else { LAUNCH };
        for completed in [false, true] {
            let mut s = Screen::new();
            s.ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut events = vec![edge(first, true), edge(first, false), edge(target, true)];
            if completed {
                events.push(edge(target, false));
            }
            s.frame(1, false, events);
            let escape = Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            s.frame(1, false, vec![escape]);
            s.frame(1, false, vec![]);
            if !completed {
                s.frame(1, false, vec![edge(target, false)]);
            }
            let clicks = if target == LAUNCH {
                s.launches.len()
            } else {
                s.neighbors
            };
            assert_eq!(clicks, usize::from(completed), "destination {target:?}");
        }
    }
}

#[test]
fn a_passive_status_resize_preserves_the_next_native_button_click() {
    let mut s = Screen::new();
    s.ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    s.status = Some(Rect::from_center_size(NEIGHBOR, vec2(30.0, 40.0)));
    s.frame(1, false, vec![]);
    s.status = Some(Rect::from_center_size(NEIGHBOR, vec2(110.0, 40.0)));
    s.frame(
        1,
        false,
        vec![
            edge(LAUNCH, true),
            edge(LAUNCH, false),
            edge(NEIGHBOR, true),
            edge(NEIGHBOR, false),
        ],
    );
    assert_eq!((s.launches.as_slice(), s.neighbors), (&[1][..], 0));
    s.frame(1, false, vec![]);
    assert_eq!(s.neighbors, 1);
}

#[test]
fn losing_focus_cancels_only_unfinished_clicks() {
    for (completed, event) in [(false, true), (true, true), (false, false), (true, false)] {
        for target in [LAUNCH, NEIGHBOR] {
            let mut s = Screen::new();
            s.ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let first = if target == LAUNCH { EMPTY } else { LAUNCH };
            let mut packet = vec![edge(first, true), edge(first, false), edge(target, true)];
            if completed {
                packet.push(edge(target, false));
            }
            s.frame(1, false, packet);
            s.focused = false;
            let loss = event.then_some(Event::WindowFocused(false));
            s.frame(1, false, loss.into_iter().collect());
            s.frame(1, false, vec![]);
            s.frame(1, false, vec![Event::WindowFocused(true)]);
            if !completed {
                s.frame(1, false, vec![edge(target, false)]);
            }
            let count = if target == LAUNCH {
                s.launches.len()
            } else {
                s.neighbors
            };
            assert_eq!(count, usize::from(completed), "destination {target:?}");
        }
    }
}

#[test]
fn a_nearby_label_only_invalidates_the_button_when_it_takes_the_hit() {
    let at = NEIGHBOR + vec2(12., 0.);
    let reply = |gap| Some(Rect::from_min_size(at + vec2(gap, -10.), vec2(60., 20.)));
    for (gap, expected) in [(4., 1), (6., 1), (-1., 0)] {
        let mut s = Screen::new();
        s.ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        s.reply = reply(3.);
        s.frame(1, false, vec![]);
        s.reply = reply(gap);
        s.frame(
            1,
            false,
            vec![
                edge(LAUNCH, true),
                edge(LAUNCH, false),
                edge(at, true),
                edge(at, false),
            ],
        );
        s.frame(1, false, vec![]);
        assert_eq!(s.launches, vec![1]);
        assert_eq!(s.neighbors, expected, "gap {gap}");
    }
}
