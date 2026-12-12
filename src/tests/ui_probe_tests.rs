// ─── tests/ui_probe_tests.rs ─────────────────────────────────────────────────
// The window's controls as `--ui-test` serves them, from a context without a window.

use egui::accesskit::{Node as AkNode, NodeId, Rect, Role, Toggled, TreeId, TreeInfo, TreeUpdate};

use crate::ui::probe::{self, Latest};

fn node(role: Role, bounds: (f64, f64)) -> AkNode {
    let mut node = AkNode::new(role);
    let (x, y) = bounds;
    node.set_bounds(Rect {
        x0: x,
        y0: y,
        x1: x + 10.0,
        y1: y + 10.0,
    });
    node
}

/// One frame of `ctx` without a renderer.
fn frame(ctx: &egui::Context, ui: impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
    let mut out = ctx.run_ui(egui::RawInput::default(), ui);
    out.textures_delta.clear();
    out
}

#[test]
fn a_snapshot_reads_top_to_bottom_without_the_root() {
    let mut button = node(Role::Button, (50.0, 0.0));
    button.set_label("PLAY");
    button.set_toggled(Toggled::True);
    button.set_disabled();
    let mut label = node(Role::Label, (0.0, 20.0));
    label.set_value("Length");
    let mut length = node(Role::SpinButton, (40.0, 20.0));
    length.set_numeric_value(240.0);
    let mut tab = node(Role::Button, (0.0, 0.0));
    tab.set_label("Steps");
    let update = TreeUpdate {
        nodes: vec![
            (NodeId(1), AkNode::new(Role::Window)),
            (NodeId(2), button),
            (NodeId(3), label),
            (NodeId(4), length),
            (NodeId(5), tab),
        ],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(4),
    };
    let shot = probe::snapshot(9, 1.5, &update);
    assert_eq!((shot.frame, shot.pixels_per_point), (9, 1.5));
    let labels: Vec<_> = shot.nodes.iter().map(|n| n.label.as_deref()).collect();
    assert_eq!(
        labels,
        [Some("Steps"), Some("PLAY"), Some("Length"), None],
        "the root is left out; a label's text is its label"
    );
    let play = &shot.nodes[1];
    assert_eq!((play.toggled, play.disabled), (Some(true), true));
    assert_eq!(play.bounds, Some([50.0, 0.0, 60.0, 10.0]));
    assert_eq!(shot.nodes[3].value.as_deref(), Some("240"));
    assert_eq!(shot.focused, Some(3));
}

#[test]
fn the_probe_keeps_each_frame_with_named_painted_items() {
    let ctx = egui::Context::default();
    let latest = Latest::default();
    probe::install(&ctx, latest.clone());
    frame(&ctx, |ui| {
        use crate::ui::next::kit::{self, icon::Icon};
        kit::icon_button(ui, "transport.play", "Play", Icon::Play, true);
        let at = egui::Rect::from_min_size(egui::pos2(10.0, 40.0), egui::vec2(5.0, 6.0));
        probe::mark(ui, ("note", 3), format_args!("Note {}", 69), at);
        // Half scrolled out on the left: only the part that shows counts.
        let clip = ui.clip_rect();
        let cut =
            egui::Rect::from_min_size(egui::pos2(clip.left() - 4.0, 60.0), egui::vec2(10.0, 6.0));
        probe::mark(ui, ("note", 4), "Cut note", cut);
        let gone = cut.translate(egui::vec2(-20.0, 0.0));
        probe::mark(ui, ("note", 5), "Hidden note", gone);
    });
    let shot = latest.lock().unwrap().clone().expect("a frame");
    let play = shot
        .nodes
        .iter()
        .find(|n| n.id.as_deref() == Some("transport.play"));
    assert_eq!(
        play.map(|n| (n.role.as_str(), n.toggled)),
        Some(("Button", Some(true)))
    );
    let note = shot
        .nodes
        .iter()
        .find(|n| n.label.as_deref() == Some("Note 69"));
    assert_eq!(note.and_then(|n| n.bounds), Some([10.0, 40.0, 15.0, 46.0]));
    let named = |name: &str| shot.nodes.iter().find(|n| n.label.as_deref() == Some(name));
    let cut = named("Cut note")
        .and_then(|n| n.bounds)
        .expect("the part that shows");
    assert_eq!(cut[2] - cut[0], 6.0, "4 of its 10 points are scrolled out");
    assert!(named("Hidden note").is_none());
    assert_eq!(ctx.global_style().animation_time, 0.0, "nothing fades");
    let first = shot.frame;

    frame(&ctx, |_| {});
    let next = latest.lock().unwrap().clone().expect("a frame");
    assert!(next.frame > first, "every frame replaces the last");
}

#[test]
fn without_the_probe_a_mark_formats_nothing() {
    struct Loud;
    impl std::fmt::Display for Loud {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            panic!("formatted without --ui-test")
        }
    }
    let ctx = egui::Context::default();
    let out = frame(&ctx, |ui| {
        probe::mark(
            ui,
            "note",
            Loud,
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(4.0, 4.0)),
        );
    });
    assert!(out.platform_output.accesskit_update.is_none());
}
