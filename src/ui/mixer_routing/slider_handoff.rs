//! egui hit-tests one pointer position per pass. Finish a Studio slider at its own
//! release position before hit-testing the next press from the same input batch.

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
    painted: Vec<(Id, Rect)>,
    pending: VecDeque<(Event, Option<Id>)>,
}

pub(super) fn painted(rail: &Response) -> Rect {
    let rect = rail
        .ctx
        .layer_transform_to_global(rail.layer_id)
        .unwrap_or_default()
        * rail.interact_rect;
    if rail.enabled() && rail.ctx.viewport_id() == ViewportId::ROOT {
        rail.ctx
            .plugin_or_default::<Handoff>()
            .lock()
            .painted
            .push((rail.id, rect));
    }
    rect
}

pub(super) fn watch(ui: &Ui, button: PointerButton, handle: &Handle, epoch: u64) {
    if ui.ctx().viewport_id() == ViewportId::ROOT {
        ui.ctx().plugin_or_default::<Handoff>().lock().owner =
            Some((button, handle.clone(), epoch));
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

    fn input_hook(&mut self, _ctx: &Context, input: &mut RawInput) {
        if input.viewport_id != ViewportId::ROOT {
            return;
        }
        if let Some((button, handle, epoch)) = self.owner.take() {
            if !self.pending.is_empty() {
                if handle.view().epoch() == epoch {
                    self.next_gesture_step(input);
                } else {
                    // Drop stale activations. Deliver viewport lifecycle and input releases
                    // in order so focus and held buttons do not leak across projects.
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
                }
            } else if let Some(release) = input.events.iter().position(|event| {
                matches!(event,
                    Event::PointerButton { button: b, pressed: false, .. } if *b == button
                )
            }) && input.events[release + 1..]
                .iter()
                .any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
            {
                // Preserve the complete suffix in order, including intervening keys and focus events.
                self.defer(input.events.drain(release + 1..));
            }
            if !self.pending.is_empty() {
                self.owner = Some((button, handle, epoch));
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
