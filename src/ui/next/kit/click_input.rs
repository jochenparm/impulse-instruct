//! egui hit-tests once per pass at the last pointer position. A button edge and
//! a later pointer move can therefore reach the wrong widget when batched.
use egui::{
    Context, Event, Id, LayerId, PointerButton, Pos2, RawInput, Rect, Response, Ui, ViewportId,
    plugin::Plugin,
};
use std::collections::VecDeque;

#[derive(Default)]
struct ClickInput {
    painted: Vec<(Rect, Id, u64)>,
    pending: VecDeque<(Event, Option<Origin>)>,
    held: bool,
    press_serial: u64,
}

/// Consecutive presses differ by one even when two clicks arrive in one frame.
/// A cancellation leaves a gap so a double-click cannot span a focus change.
pub(in crate::ui::next) fn press_serial(ctx: &Context) -> u64 {
    ctx.plugin_or_default::<ClickInput>().lock().press_serial
}

/// The native layer, widgets and semantic targets under a deferred press.
/// Egui still resolves the hit itself. If its candidates changed since the
/// events arrived, the press must not transfer to the newly exposed control.
#[derive(PartialEq)]
struct Origin {
    layer: Option<LayerId>,
    widgets: Vec<egui::WidgetRect>,
    targets: Vec<(Id, u64)>,
}

impl Origin {
    fn still_hits(&self, now: &Self, at: Pos2) -> bool {
        if self.layer != now.layer || self.targets != now.targets {
            return false;
        }
        if self.widgets == now.widgets {
            return true;
        }

        // Widgets on another layer can shield controls even if they only hover.
        let mut layers = self.widgets.iter().chain(&now.widgets).map(|w| w.layer_id);
        let first = layers.next();
        if layers.any(|layer| Some(layer) != first) {
            return false;
        }
        // Within one layer egui ranks enabled click/drag candidates by distance
        // and paint order. Containment distinguishes a child from a drag background.
        // Changes to a label, or to an edge away from the press, need not cancel it.
        let candidates = |widgets: &[egui::WidgetRect]| {
            widgets
                .iter()
                .copied()
                .filter(|w| w.enabled && w.sense.interactive())
                .collect::<Vec<_>>()
        };
        let old = candidates(&self.widgets);
        let new = candidates(&now.widgets);
        // A direct click wins over every nearby widget on this layer. Compare
        // the stack at the pointer, including drag surfaces that can cover a
        // button. A label outside the button can move without taking the hit.
        if old
            .iter()
            .any(|w| w.sense.senses_click() && w.interact_rect.contains(at))
        {
            let direct = |w: &&egui::WidgetRect| w.interact_rect.contains(at);
            let identity = |w: &egui::WidgetRect| (w.id, w.sense);
            return old
                .iter()
                .filter(direct)
                .map(identity)
                .eq(new.iter().filter(direct).map(identity));
        }
        old.len() == new.len()
            && old.iter().zip(&new).all(|(a, b)| {
                a.id == b.id
                    && a.sense == b.sense
                    && a.interact_rect.distance_sq_to_pos(at)
                        == b.interact_rect.distance_sq_to_pos(at)
                    && old.iter().zip(&new).all(|(child_a, child_b)| {
                        a.interact_rect.contains_rect(child_a.interact_rect)
                            == b.interact_rect.contains_rect(child_b.interact_rect)
                    })
            })
    }
}

pub(super) fn painted(r: &Response, generation: u64) {
    if !r.enabled() || r.ctx.viewport_id() != ViewportId::ROOT {
        return;
    }
    let rect = r
        .ctx
        .layer_transform_to_global(r.layer_id)
        .unwrap_or_default()
        * r.interact_rect;
    let radius = r.ctx.global_style().interaction.interact_radius;
    let held = r.is_pointer_button_down_on() && r.ctx.input(|i| i.pointer.primary_down());
    let plugin = r.ctx.plugin_or_default::<ClickInput>();
    let mut input = plugin.lock();
    input.painted.push((rect.expand(radius), r.id, generation));
    input.held |= held;
}

fn pos(e: &Event) -> Option<Pos2> {
    match e {
        Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } => Some(*p),
        _ => None,
    }
}

fn primary(e: &Event) -> Option<bool> {
    match e {
        Event::PointerButton {
            button: PointerButton::Primary,
            pressed,
            ..
        } => Some(*pressed),
        _ => None,
    }
}

/// Keep a complete same-position click together. Separate an edge from a
/// different position, or a release from the next press even at the same spot.
fn boundary<'a>(events: impl Iterator<Item = &'a Event>) -> Option<usize> {
    let mut edge = None;
    let mut released = false;
    let mut cancelled = false;
    for (i, event) in events.enumerate() {
        if cancels(event) {
            if edge.is_some() {
                return Some(i);
            }
            cancelled = true;
        }
        if let Some(at) = pos(event) {
            if edge.is_some_and(|p| p != at)
                || ((released || cancelled) && primary(event) == Some(true))
            {
                return Some(i);
            }
            if let Some(down) = primary(event) {
                edge = Some(at);
                released = !down;
            }
        }
    }
    None
}

fn cancels(e: &Event) -> bool {
    matches!(
        e,
        Event::WindowFocused(false)
            | Event::PointerGone
            | Event::Key {
                key: egui::Key::Escape,
                pressed: true,
                ..
            }
    )
}

pub(super) fn cancelled(ctx: &Context) -> bool {
    let (focused, cancel) = ctx.input(|i| (i.focused, i.events.iter().any(cancels)));
    // RawInput already reports the new focus while earlier clicks can still
    // be in flight. Cancel on the pass that delivers the actual focus loss.
    cancel
        || (!focused
            && !ctx
                .plugin_or_default::<ClickInput>()
                .lock()
                .focus_loss_queued())
}

impl ClickInput {
    fn focus_loss_queued(&self) -> bool {
        self.pending
            .iter()
            .any(|(e, _)| matches!(e, Event::WindowFocused(false)))
    }

    fn defer(&mut self, ctx: &Context, events: Vec<Event>) {
        for event in events {
            // A cancellation can still withdraw a press that has never reached egui.
            // A release already in the queue completed its click before the cancellation.
            if cancels(&event)
                && let Some(i) = self
                    .pending
                    .iter()
                    .rposition(|(e, _)| primary(e).is_some() || cancels(e))
                && primary(&self.pending[i].0) == Some(true)
            {
                self.pending.remove(i);
            }
            let origin = if primary(&event) == Some(true) {
                Some(self.origin(ctx, pos(&event).unwrap()))
            } else {
                None
            };
            self.pending.push_back((event, origin));
        }
    }

    fn origin(&self, ctx: &Context, at: Pos2) -> Origin {
        let radius = ctx.global_style().interaction.interact_radius;
        let layer = ctx.layer_id_at(at);
        let mut layers = ctx.viewport(|v| v.prev_pass.widgets.layer_ids().collect::<Vec<_>>());
        let transforms = ctx.memory(|m| {
            let order = m.layer_ids().collect::<Vec<_>>();
            layers.retain(|&layer| m.allows_interaction(layer));
            layers.sort_by_key(|layer| {
                (
                    layer.order,
                    order.iter().position(|l| l == layer),
                    layer.id.value(),
                )
            });
            layers
                .into_iter()
                .map(|l| (l, m.to_global.get(&l).copied().unwrap_or_default()))
                .collect::<Vec<_>>()
        });
        let widgets = ctx.viewport(|v| {
            transforms
                .into_iter()
                .flat_map(|(layer, transform)| {
                    v.prev_pass
                        .widgets
                        .get_layer(layer)
                        .map(move |w| w.transform(transform))
                        .filter(|w| w.interact_rect.expand(radius).contains(at))
                })
                .collect()
        });
        let targets = self
            .painted
            .iter()
            .filter(|(r, _, _)| r.contains(at))
            .map(|&(_, id, version)| (id, version))
            .collect();
        Origin {
            layer,
            widgets,
            targets,
        }
    }
}

impl Plugin for ClickInput {
    fn debug_name(&self) -> &'static str {
        "Guarded button clicks"
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        if input.viewport_id != ViewportId::ROOT {
            return;
        }
        if !input.focused
            && !self.pending.is_empty()
            && !self.focus_loss_queued()
            && !input
                .events
                .iter()
                .any(|e| matches!(e, Event::WindowFocused(false)))
        {
            // Some backends only update the focus flag. Order that change
            // after the previous packet and before any newly supplied edges.
            self.defer(ctx, vec![Event::WindowFocused(false)]);
        }
        if self.pending.is_empty() {
            if let Some(cut) = boundary(input.events.iter())
                && (self.held
                    || input
                        .events
                        .iter()
                        .filter_map(pos)
                        .any(|p| self.painted.iter().any(|(r, _, _)| r.contains(p))))
            {
                self.defer(ctx, input.events.split_off(cut));
            }
        } else {
            self.defer(ctx, std::mem::take(&mut input.events));
            let count =
                boundary(self.pending.iter().map(|(event, _)| event)).unwrap_or(self.pending.len());
            for _ in 0..count {
                let (event, origin) = self.pending.pop_front().unwrap();
                if let Some(old) = origin
                    && let Some(at) = pos(&event)
                    && !old.still_hits(&self.origin(ctx, at), at)
                {
                    continue;
                }
                input.events.push(event);
            }
        }
        self.painted.clear();
        // Cancellations are delivered in order by boundary(), after any completed click.
        if input
            .events
            .iter()
            .any(|e| cancels(e) || primary(e) == Some(false))
        {
            self.held = false;
        }
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        if ui.ctx().viewport_id() == ViewportId::ROOT {
            // Count the events actually delivered after the input hooks split a batch,
            // including presses on widgets that don't use a double-click action.
            ui.input(|i| {
                if !i.focused && !self.focus_loss_queued() {
                    self.press_serial += 1;
                }
                for event in &i.events {
                    if cancels(event) || matches!(event, Event::PointerButton { pressed: true, .. })
                    {
                        self.press_serial += 1;
                    }
                }
            });
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        if ui.ctx().viewport_id() == ViewportId::ROOT && !self.pending.is_empty() {
            ui.ctx()
                .request_discard("hit-test the next pointer position");
            if !ui.ctx().will_discard() {
                ui.ctx().request_repaint();
            }
        }
    }
}

#[cfg(test)]
mod tests;
