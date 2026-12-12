//! egui hit-tests one pointer position per pass. Deliver Studio slider presses and
//! releases at their own positions, even if a complete drag arrives between paints.

use std::collections::VecDeque;

use crate::{conductor::Handle, ui::next::kit};
use egui::{
    Context, Event, Id, PointerButton, Pos2, RawInput, Rect, Response, Ui, ViewportId,
    plugin::Plugin,
};

/// The mixer lives in the root viewport. Its input never follows a floating editor.
#[derive(Default)]
struct Handoff {
    owner: Option<(PointerButton, Handle, u64)>,
    buttons: kit::DragButtons,
    painted: Vec<(Id, Rect)>,
    painted_project: Option<(Handle, u64)>,
    pending: VecDeque<(Event, Option<Press>)>,
}

#[derive(PartialEq)]
struct Press {
    rail: Option<Id>,
    targets: Vec<(Id, u64)>,
}

impl Press {
    fn at(ctx: &Context, rails: &[(Id, Rect)], at: Pos2) -> Self {
        Self {
            rail: target_at(rails, at),
            targets: kit::guarded_targets(ctx, at),
        }
    }
}

pub(super) fn painted(rail: &Response, handle: &Handle, epoch: u64) -> Rect {
    let rect = rail
        .ctx
        .layer_transform_to_global(rail.layer_id)
        .unwrap_or_default()
        * rail.interact_rect;
    if rail.enabled() && rail.ctx.viewport_id() == ViewportId::ROOT {
        let plugin = rail.ctx.plugin_or_default::<Handoff>();
        let mut handoff = plugin.lock();
        handoff.painted.push((rail.id, rect));
        handoff
            .painted_project
            .get_or_insert_with(|| (handle.clone(), epoch));
    }
    rect
}

/// egui clears its native drag on any button release. Only the original,
/// still-displayed control may reclaim it while the initiating button stays down.
/// A slider combines the rail and number field responses. The stopped child
/// owns the drag even when the combined response carries the other child's ID.
pub(super) fn continue_drag(rail: &Response, owner: Option<PointerButton>) {
    if let Some(owner) = owner
        && rail.enabled()
        && rail.drag_stopped()
        && let Some(child) = rail.ctx.drag_stopped_id()
        && rail.ctx.dragged_id().is_none()
        && rail.ctx.input(|i| {
            i.focused
                && !i.key_pressed(egui::Key::Escape)
                && i.pointer.button_down(owner)
                && i.pointer.any_released()
                && !i.pointer.button_released(owner)
        })
    {
        rail.ctx.set_dragged_id(child);
    }
}

pub(super) fn watch(ui: &Ui, button: PointerButton, handle: &Handle, epoch: u64) {
    if ui.ctx().viewport_id() == ViewportId::ROOT {
        let plugin = ui.ctx().plugin_or_default::<Handoff>();
        let mut handoff = plugin.lock();
        // The numeric field waits for motion to distinguish a drag from a click.
        // Protect the button as soon as the displayed slider accepts its press.
        handoff.buttons.held = Some(button);
        if handoff.pending.is_empty() {
            handoff.owner = Some((button, handle.clone(), epoch));
        }
    }
}

fn target_at(rails: &[(Id, Rect)], pos: Pos2) -> Option<Id> {
    rails
        .iter()
        .find(|(_, rect)| rect.contains(pos))
        .map(|(id, _)| *id)
}

impl Handoff {
    fn defer(&mut self, ctx: &Context, events: impl Iterator<Item = Event>) {
        self.pending.extend(events.map(|event| {
            let target = match event {
                Event::PointerButton {
                    pos, pressed: true, ..
                } => Some(Press::at(ctx, &self.painted, pos)),
                _ => None,
            };
            (event, target)
        }));
    }

    fn next_gesture_step(&mut self, ctx: &Context, input: &mut RawInput) {
        self.defer(ctx, input.events.drain(..));
        while let Some((event, shown)) = self.pending.pop_front() {
            if let Event::PointerButton {
                pos, pressed: true, ..
            } = event
                && Some(Press::at(ctx, &self.painted, pos)) != shown
            {
                // The original target disappeared, moved, or now has a different allocation.
                continue;
            }
            let boundary = matches!(event, Event::PointerButton { .. });
            input.events.push(event);
            if boundary {
                break;
            }
        }
    }
}

impl Plugin for Handoff {
    fn debug_name(&self) -> &'static str {
        "Studio slider handoff"
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        if input.viewport_id != ViewportId::ROOT {
            return;
        }
        let mut owner = self.owner.take();
        if let Some((_, handle, epoch)) = &owner
            && handle.view().epoch() != *epoch
        {
            // Release old buttons and propagate focus changes, without activating
            // deferred edits in the new project.
            let lifecycle = self.pending.drain(..).map(|(event, _)| event).filter(|e| {
                matches!(
                    e,
                    Event::WindowFocused(_)
                        | Event::PointerGone
                        | Event::Key { pressed: false, .. }
                        | Event::PointerButton { pressed: false, .. }
                )
            });
            input.events.splice(..0, lifecycle);
            owner = None;
            self.buttons.held = None;
        }
        let rail_press = |e: &Event| match e {
            Event::PointerButton {
                pos,
                button,
                pressed: true,
                ..
            } if target_at(&self.painted, *pos).is_some() => Some(*button),
            _ => None,
        };
        if let Some((handle, epoch)) = self.painted_project.take()
            && let Some(button) = input.events.iter().find_map(rail_press)
        {
            if handle.view().epoch() == epoch {
                owner.get_or_insert((button, handle, epoch));
            } else {
                input.events.retain(|e| rail_press(e).is_none());
            }
        }
        if owner.is_some() {
            // Stop the pass at the edge, including when a release is only
            // followed by motion. egui must see its position unchanged.
            self.next_gesture_step(ctx, input);
            if !self.pending.is_empty() {
                self.owner = owner;
            }
        }
        self.buttons.filter(ctx, &mut input.events);
        self.painted.clear();
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        if ui.ctx().viewport_id() == ViewportId::ROOT && !self.pending.is_empty() {
            ui.ctx()
                .request_discard("hit-test the fresh Studio slider press");
            if !ui.ctx().will_discard() {
                ui.ctx().request_repaint();
            }
        }
    }
}

#[test]
fn deferred_presses_stay_with_their_viewport_and_project() {
    use crate::command::Author;
    use egui::{Modifiers, PointerButton::Primary};

    let (handle, _ports, _thread) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    let ctx = Context::default();
    let pointer = |pressed| Event::PointerButton {
        pos: Pos2::ZERO,
        button: Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let mut hook = Handoff {
        owner: Some((Primary, handle.clone(), handle.view().epoch())),
        ..Default::default()
    };
    let mut root = RawInput {
        events: vec![pointer(false), pointer(true), Event::WindowFocused(false)],
        ..Default::default()
    };
    hook.input_hook(&ctx, &mut root);
    assert_eq!(root.events, vec![pointer(false)]);

    let mut editor = RawInput {
        viewport_id: ViewportId::from_hash_of("editor"),
        ..Default::default()
    };
    hook.input_hook(&ctx, &mut editor);
    assert!(editor.events.is_empty());

    handle
        .open(Default::default(), vec![], Author::User, "Open project")
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    root.events = vec![Event::WindowFocused(true)];
    hook.input_hook(&ctx, &mut root);
    assert_eq!(
        root.events,
        vec![Event::WindowFocused(false), Event::WindowFocused(true)]
    );
}

#[test]
fn old_rail_presses_are_ignored_while_other_input_keeps_its_order() {
    use crate::command::Author;
    use egui::Modifiers;

    let (handle, _ports, _thread) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(80.0, 20.0));
    let mut hook = Handoff {
        painted: vec![(Id::unique("send"), rect)],
        painted_project: Some((handle.clone(), handle.view().epoch())),
        ..Default::default()
    };
    handle
        .open(Default::default(), vec![], Author::User, "Open project")
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let other = egui::pos2(100.0, 40.0);
    let unchanged = vec![
        button(rect.center(), false),
        Event::PointerMoved(other),
        button(other, true),
        Event::Text("x".into()),
        button(other, false),
        Event::WindowFocused(false),
    ];
    let mut events = vec![button(rect.center(), true)];
    events.extend_from_slice(&unchanged);
    let mut input = RawInput {
        events,
        ..Default::default()
    };
    hook.input_hook(&Context::default(), &mut input);
    assert_eq!(input.events, unchanged);
    assert!(hook.pending.is_empty());
}

#[test]
fn a_press_after_a_send_edit_stays_with_the_displayed_jam() {
    use egui::{Modifiers, PointerButton::Primary, Sense, pos2, vec2};

    let (handle, _ports, _thread) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    let epoch = handle.view().epoch();
    let send = pos2(100., 40.);
    let end = pos2(135., 40.);
    let stop = pos2(225., 40.);
    let edge = |pos, pressed| Event::PointerButton {
        pos,
        button: Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    for slider_first in [true, false] {
        // A send click and a full send drag can both precede Stop in one input packet.
        for (from, next) in [(end, 1), (end, 2), (send, 1), (send, 2)] {
            let ctx = Context::default();
            let mut level = 0.5;
            let mut stops = vec![];
            let mut paint = |jam, events| {
                let mut output = ctx.run_ui(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let mut slider = |ui: &mut Ui| {
                            let rail = ui.put(
                                Rect::from_center_size(send, vec2(100., 24.)),
                                egui::Slider::new(&mut level, 0.0..=1.0).show_value(false),
                            );
                            painted(&rail, &handle, epoch);
                        };
                        if slider_first {
                            slider(ui);
                        }
                        let button = ui.interact(
                            Rect::from_center_size(stop, vec2(60., 28.)),
                            Id::unique("Stop"),
                            Sense::click(),
                        );
                        if let Some(target) = kit::clicked_target(&button, epoch, jam) {
                            stops.push(target);
                        }
                        if !slider_first {
                            slider(ui);
                        }
                    },
                );
                output.textures_delta.clear();
            };
            paint(1, vec![]);
            paint(1, vec![]);
            let mut events = vec![Event::PointerMoved(from), edge(from, true)];
            if from != end {
                events.push(Event::PointerMoved(end));
            }
            events.extend([
                edge(end, false),
                Event::PointerMoved(stop),
                edge(stop, true),
                edge(stop, false),
            ]);
            paint(next, events);
            for _ in 0..4 {
                if ctx.has_requested_repaint() {
                    paint(next, vec![]);
                }
            }
            paint(next, vec![edge(stop, true), edge(stop, false)]);
            assert!(level > 0.7);
            assert_eq!(stops, if next == 1 { vec![1, 1] } else { vec![2] });
        }
    }
}
