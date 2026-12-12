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
    ctx.input(|i| !i.focused || i.events.iter().any(cancels))
}

impl ClickInput {
    fn defer(&mut self, ctx: &Context, events: Vec<Event>) {
        for event in events {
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
        if !input.focused || input.events.iter().any(cancels) {
            self.pending.retain(|(e, _)| primary(e) != Some(true));
            self.held = false;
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
                    && old != self.origin(ctx, pos(&event).unwrap())
                {
                    continue;
                }
                input.events.push(event);
            }
        }
        self.painted.clear();
        if input.events.iter().any(|e| primary(e) == Some(false)) {
            self.held = false;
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
