//! egui hit-tests one pointer position per pass. Deliver Studio slider presses and
//! releases at their own positions, even if a complete drag arrives between paints.

use std::collections::VecDeque;

use crate::conductor::Handle;
use egui::{
    Context, Event, Id, PointerButton, Pos2, RawInput, Rect, Response, Ui, ViewportId,
    plugin::Plugin,
};

/// The mixer lives in the root viewport. Its input never follows a floating editor.
#[derive(Default)]
struct Handoff {
    owner: Option<(PointerButton, Handle, u64)>,
    dragged_child: Option<(PointerButton, Id)>,
    ignored_presses: [bool; egui::NUM_POINTER_BUTTONS],
    painted: Vec<(Id, Rect)>,
    painted_project: Option<(Handle, u64)>,
    pending: VecDeque<(Event, Option<Id>)>,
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
        && rail.dragged_by(owner)
        && let Some(child) = rail.ctx.dragged_id()
        && rail.ctx.viewport_id() == ViewportId::ROOT
    {
        rail.ctx.plugin_or_default::<Handoff>().lock().dragged_child = Some((owner, child));
    }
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
    fn defer(&mut self, events: impl Iterator<Item = Event>) {
        self.pending.extend(events.map(|event| {
            let target = match event {
                Event::PointerButton {
                    pos, pressed: true, ..
                } => target_at(&self.painted, pos),
                _ => None,
            };
            (event, target)
        }));
    }

    fn next_gesture_step(&mut self, input: &mut RawInput) {
        self.defer(input.events.drain(..));
        while let Some((event, shown)) = self.pending.pop_front() {
            if let Event::PointerButton {
                pos, pressed: true, ..
            } = event
                && target_at(&self.painted, pos) != shown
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
            self.dragged_child = None;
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
            self.next_gesture_step(input);
            if !self.pending.is_empty() {
                self.owner = owner;
            }
        }
        // DragValue resets its fractional movement on *any* button edge and a
        // primary click enters text mode. Keep unrelated edges out of an
        // active drag. A button can still carry motion, so deliver its position.
        let drag = self.dragged_child.take().filter(|(button, child)| {
            ctx.dragged_id() == Some(*child)
                && ctx.input(|i| i.focused && i.pointer.button_down(*button))
        });
        for event in &mut input.events {
            if let Event::PointerButton {
                pos,
                button,
                pressed,
                ..
            } = *event
            {
                let ignored = &mut self.ignored_presses[button as usize];
                if pressed {
                    *ignored = drag.is_some_and(|(owner, _)| owner != button);
                }
                if *ignored {
                    *event = Event::PointerMoved(pos);
                    *ignored = pressed;
                }
            }
        }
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
