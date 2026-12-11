//! The window's controls for tests (`--ui-test`): egui's accessibility tree
//! of each frame, kept as a [`Snapshot`] that `GET /api/ui/tree` serves.
//! Accessibility is turned on in egui only; nothing reaches a screen reader.

use std::sync::{Arc, Mutex};

use egui::accesskit::{self, Toggled, TreeUpdate};
use serde::Serialize;

/// One node of the tree: a control, a label, a container or a marked item.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Node {
    /// Stable identifier assigned by the window, independent of the displayed text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub role: String,
    /// A label's text is its label too.
    pub label: Option<String>,
    /// Text or number the control shows.
    pub value: Option<String>,
    /// `[left, top, right, bottom]` in points from the window's top left.
    pub bounds: Option<[f64; 4]>,
    pub toggled: Option<bool>,
    pub disabled: bool,
}

/// One frame's tree, nodes in reading order (top to bottom, left to right).
#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub frame: u64,
    /// Index in `nodes` of the focused node.
    pub focused: Option<usize>,
    pub pixels_per_point: f32,
    pub nodes: Vec<Node>,
}

/// The latest frame's snapshot, shared with the API.
pub type Latest = Arc<Mutex<Option<Arc<Snapshot>>>>;

/// The snapshot of one accessibility update, without its root window.  Pure.
pub fn snapshot(frame: u64, pixels_per_point: f32, update: &TreeUpdate) -> Snapshot {
    let root = update.tree.as_ref().map(|tree| tree.root);
    let mut nodes: Vec<_> = update
        .nodes
        .iter()
        .filter(|(id, _)| Some(*id) != root)
        .map(|(id, node)| {
            let role = node.role();
            let value = node.value().map(str::to_owned);
            let label = node.label().map(str::to_owned).or_else(|| {
                // egui puts a label's text in its value.
                (role == accesskit::Role::Label)
                    .then(|| value.clone())
                    .flatten()
            });
            let item = Node {
                id: node.author_id().map(str::to_owned),
                role: format!("{role:?}"),
                label,
                value: value.or_else(|| node.numeric_value().map(|v| v.to_string())),
                bounds: node.bounds().map(|r| [r.x0, r.y0, r.x1, r.y1]),
                toggled: node.toggled().and_then(|t| match t {
                    Toggled::True => Some(true),
                    Toggled::False => Some(false),
                    Toggled::Mixed => None,
                }),
                disabled: node.is_disabled(),
            };
            (*id, item)
        })
        .collect();
    let top_left = |n: &Node| n.bounds.map_or([f64::MAX; 2], |b| [b[1], b[0]]);
    nodes.sort_by(|a, b| {
        top_left(&a.1)
            .partial_cmp(&top_left(&b.1))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Snapshot {
        frame,
        focused: nodes.iter().position(|(id, _)| *id == update.focus),
        pixels_per_point,
        nodes: nodes.into_iter().map(|(_, node)| node).collect(),
    }
}

struct Probe(Latest);

impl egui::Plugin for Probe {
    fn debug_name(&self) -> &'static str {
        "ui-probe"
    }

    // egui-winit drops the update without its accesskit feature, so it is read here.
    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        let Some(update) = &output.platform_output.accesskit_update else {
            return;
        };
        let shot = Arc::new(snapshot(
            ctx.cumulative_frame_nr(),
            output.pixels_per_point,
            update,
        ));
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(shot);
    }
}

/// Keep every frame's tree in `latest`.  Menus and dialogs then appear at
/// once, so a screenshot never catches one fading in.
pub fn install(ctx: &egui::Context, latest: Latest) {
    ctx.all_styles_mut(|style| style.animation_time = 0.0);
    ctx.enable_accesskit();
    ctx.add_plugin(Probe(latest));
}

/// Attach a stable identifier to the control's own accessibility node.
pub fn identify(response: &egui::Response, id: &str) {
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_author_id(id));
}

/// Attach the public test id to a shared control while keeping its response usable.
pub(super) fn identified(response: egui::Response, id: &str) -> egui::Response {
    identify(&response, id);
    response
}

/// A named node for a painted item without a widget of its own (a note, a
/// clip), at the part of `rect` that shows; `label` is formatted only while
/// the tree is kept.
pub fn mark(
    ui: &egui::Ui,
    id_salt: impl egui::AsIdSalt,
    label: impl std::fmt::Display,
    rect: egui::Rect,
) {
    let rect = rect.intersect(ui.clip_rect());
    if !ui.is_visible() || !rect.is_positive() {
        return;
    }
    ui.ctx()
        .accesskit_node_builder(ui.make_persistent_id(id_salt), |node| {
            node.set_label(label.to_string());
            node.set_bounds(accesskit::Rect {
                x0: rect.min.x.into(),
                y0: rect.min.y.into(),
                x1: rect.max.x.into(),
                y1: rect.max.y.into(),
            });
        });
}
