use super::{InsertParamTarget, MixerRouting};
use crate::{
    command::{At, Author, Command, Created, Transaction},
    conductor,
    engine::params::Parameters,
    model::StripRef,
};
use egui::{
    Context, Event, PointerButton, Pos2, RawInput, Rect,
    accesskit::{Action, ActionData, ActionRequest, TreeId},
    vec2,
};
use km_ipc::wire::ParamInfo;
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy)]
enum Change {
    ReplaceWhileHeld,
    ReplaceBeforePressFrame,
    RescanBeforePressFrame,
}

#[test]
fn a_slider_pressed_before_motion_cannot_edit_a_replacement_insert() {
    check_slider(Change::ReplaceWhileHeld, PointerButton::Primary);
}

#[test]
fn pressing_the_previously_drawn_insert_cannot_edit_its_replacement() {
    check_slider(Change::ReplaceBeforePressFrame, PointerButton::Primary);
}

#[test]
fn pressing_a_parameter_row_during_rescan_cannot_edit_its_new_parameter() {
    check_slider(Change::RescanBeforePressFrame, PointerButton::Primary);
}

#[test]
fn a_secondary_drag_stays_with_its_original_insert_until_release() {
    check_slider(Change::ReplaceWhileHeld, PointerButton::Secondary);
}

fn submit(handle: &conductor::Handle, cmds: Vec<Command>) -> conductor::Done {
    handle
        .submit(Transaction {
            author: Author::User,
            label: "test".into(),
            at: At::Now,
            cmds,
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap()
}

fn publish(
    handle: &conductor::Handle,
    insert: crate::model::InsertId,
    first: u32,
    steps: u32,
) -> InsertParamTarget {
    let bank = Arc::new(Parameters::new(
        "clap:fx".into(),
        [first, first + 1]
            .map(|id| ParamInfo {
                id,
                name: format!("Gain {id}"),
                min: 0.0,
                max: 1.0,
                value: 0.5,
                steps,
                ..Default::default()
            })
            .into(),
    ));
    let view = handle.view();
    let project = &view.session.project;
    handle
        .shared()
        .publish_insert_controls(project, [(insert, bank.clone())].into_iter());
    InsertParamTarget {
        epoch: view.epoch(),
        strip: StripRef::Master,
        insert,
        instance: project.insert(insert).unwrap().2.instance(),
        bank,
    }
}

fn install(handle: &conductor::Handle) -> InsertParamTarget {
    install_with_steps(handle, 2)
}

fn install_with_steps(handle: &conductor::Handle, steps: u32) -> InsertParamTarget {
    let strip = StripRef::Master;
    let plugin = "clap:fx";
    let done = submit(
        handle,
        vec![Command::AddInsert {
            strip,
            plugin: plugin.into(),
            at: None,
        }],
    );
    let [Created::Insert(insert)] = done.created[..] else {
        panic!("expected one new insert")
    };
    publish(handle, insert, 1, steps)
}

/// Real insert sliders, in display order, and their native AccessKit identities.
fn frame_rows<'a>(
    ctx: &'a Context,
    handle: &'a conductor::Handle,
) -> impl FnMut(&InsertParamTarget, Vec<Event>) -> Vec<(egui::accesskit::NodeId, Rect)> + 'a {
    frame_controls(ctx, handle, egui::accesskit::Role::Slider)
}

fn frame_controls<'a>(
    ctx: &'a Context,
    handle: &'a conductor::Handle,
    role: egui::accesskit::Role,
) -> impl FnMut(&InsertParamTarget, Vec<Event>) -> Vec<(egui::accesskit::NodeId, Rect)> + 'a {
    let mut panel = MixerRouting::default();
    move |target, events| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 300.0))),
                events,
                ..Default::default()
            },
            |ui| {
                ui.push_id(("insert", target.insert), |ui| {
                    panel.params(ui, handle, target.clone())
                });
                panel.finish_drag(ui, handle);
            },
        );
        output.textures_delta.clear();
        let update = output.platform_output.accesskit_update.unwrap();
        let mut rows: Vec<_> = update
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == role)
            .map(|(id, node)| {
                let b = node.bounds().unwrap();
                (
                    *id,
                    Rect::from_min_max(
                        Pos2::new(b.x0 as f32, b.y0 as f32),
                        Pos2::new(b.x1 as f32, b.y1 as f32),
                    ),
                )
            })
            .collect();
        rows.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
        rows
    }
}

/// Replace the top slider, attempt the stale gesture, then make a fresh edit.
fn check_slider(change: Change, physical: PointerButton) {
    let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut rows = frame_rows(&ctx, &handle);
    let mut frame = |target: &InsertParamTarget, events| rows(target, events)[0];
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: physical,
        pressed,
        modifiers: Default::default(),
    };

    let original = install(&handle);
    let (old_node, bounds) = frame(&original, vec![]);
    let thumb = bounds.center();
    let end = Pos2::new(bounds.right() - 1.0, thumb.y);
    let press = || vec![Event::PointerMoved(thumb), button(thumb, true)];
    if matches!(change, Change::ReplaceWhileHeld) {
        frame(&original, press());
        assert!(ctx.input(|i| i.pointer.button_down(physical)));
        assert_eq!(original.bank.value(0), 0.5);
    }

    let replacement = match change {
        Change::RescanBeforePressFrame => publish(&handle, original.insert, 2, 2),
        _ => {
            assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
            install(&handle)
        }
    };
    assert_eq!(replacement.insert, original.insert);
    let before = handle.view();
    if !matches!(change, Change::ReplaceWhileHeld) {
        frame(&replacement, press());
    }
    frame(&replacement, vec![Event::PointerMoved(end)]);
    assert_eq!(
        replacement.bank.value(0),
        0.5,
        "stale motion previewed on the replacement"
    );
    assert_eq!(original.bank.value(0), 0.5);
    frame(&replacement, vec![button(end, false)]);
    // The empty transaction waits behind the queued release without changing the model.
    submit(&handle, vec![]);
    let after = handle.view();
    let saved = |view: &conductor::View| {
        view.session
            .project
            .insert(replacement.insert)
            .unwrap()
            .2
            .params
            .get(&replacement.bank.info[0].id)
            .copied()
    };
    assert_eq!(saved(&after), None);
    assert_eq!(after.history_cursor, before.history_cursor);
    assert_eq!(after.session.project.rev, before.session.project.rev);

    frame(
        &replacement,
        vec![Event::PointerMoved(thumb), button(thumb, true)],
    );
    frame(&replacement, vec![Event::PointerMoved(end)]);
    assert_eq!(replacement.bank.value(0), 1.0);
    // Releasing another button cannot finish a gesture whose owner is still down.
    let other = if physical == PointerButton::Secondary {
        PointerButton::Primary
    } else {
        PointerButton::Secondary
    };
    let other_button = |pressed| Event::PointerButton {
        pos: end,
        button: other,
        pressed,
        modifiers: Default::default(),
    };
    frame(&replacement, vec![other_button(true), other_button(false)]);
    submit(&handle, vec![]);
    assert_eq!(handle.view().history_cursor, after.history_cursor);
    frame(&replacement, vec![button(end, false)]);
    submit(&handle, vec![]);
    let fresh = handle.view();
    assert_eq!(saved(&fresh), Some(1.0));
    assert_eq!(fresh.history_cursor, after.history_cursor + 1);
    assert_eq!(fresh.session.project.rev, after.session.project.rev + 1);
    assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
    assert_eq!(saved(&handle.view()), Some(0.5));

    let action = |target_node, action, data| {
        Event::AccessKitActionRequest(ActionRequest {
            target_node,
            action,
            data,
            target_tree: TreeId::ROOT,
        })
    };
    let set = |node| action(node, Action::SetValue, Some(ActionData::NumericValue(0.0)));
    let (new_node, _) = frame(&replacement, vec![set(old_node)]);
    submit(&handle, vec![]);
    assert_eq!(saved(&handle.view()), Some(0.5));
    frame(&replacement, vec![set(new_node)]);
    submit(&handle, vec![]);
    assert_eq!(saved(&handle.view()), Some(0.0));
    frame(&replacement, vec![action(new_node, Action::Focus, None)]);
    frame(
        &replacement,
        vec![Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
    );
    submit(&handle, vec![]);
    assert_eq!(saved(&handle.view()), Some(0.5));
}

#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Grouped,
    Separate,
    OtherButtonTapped,
}

#[test]
fn tapping_another_button_keeps_the_held_parameter_moving() {
    check_handoff(
        Transfer::OtherButtonTapped,
        PointerButton::Primary,
        PointerButton::Secondary,
    );
    check_handoff(
        Transfer::OtherButtonTapped,
        PointerButton::Secondary,
        PointerButton::Primary,
    );
}

#[test]
fn same_frame_handoff_between_insert_parameters_uses_each_release_position() {
    check_handoff(
        Transfer::Grouped,
        PointerButton::Primary,
        PointerButton::Primary,
    );
    check_handoff(
        Transfer::Grouped,
        PointerButton::Secondary,
        PointerButton::Primary,
    );
}

#[test]
fn same_frame_handoff_preserves_a_fresh_secondary_parameter_drag() {
    check_handoff(
        Transfer::Grouped,
        PointerButton::Primary,
        PointerButton::Secondary,
    );
}

#[test]
fn separate_frame_handoff_preserves_each_insert_edit() {
    check_handoff(
        Transfer::Separate,
        PointerButton::Primary,
        PointerButton::Secondary,
    );
}

fn check_handoff(transfer: Transfer, a: PointerButton, b: PointerButton) {
    let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
    let target = install(&handle);
    let history = handle.view().history_cursor;
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut frame = frame_rows(&ctx, &handle);
    let rows = frame(&target, vec![]);
    let a_rail = rows[0].1;
    let b_rail = rows[1].1;
    let event = |pos, button, pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Default::default(),
    };
    let press = |pos, button| vec![Event::PointerMoved(pos), event(pos, button, true)];
    let at = |r: Rect, x| Pos2::new(x, r.center().y);
    let a_preview = at(a_rail, a_rail.left() + 1.0);
    let a_release = at(a_rail, a_rail.right() - 1.0);
    let b_press = at(b_rail, b_rail.left() + 1.0);
    let b_release = at(b_rail, b_rail.right() - 1.0);
    frame(&target, press(a_rail.center(), a));
    frame(&target, vec![Event::PointerMoved(a_preview)]);
    assert_eq!(target.bank.value(0), 0.0);
    // A ends on the right, while B begins on the left. Both coordinates
    // are physically meaningful even when both transitions reach one UI pass.
    let mut release = vec![Event::PointerMoved(a_release), event(a_release, a, false)];
    if transfer == Transfer::Grouped {
        release.extend(press(b_press, b));
        frame(&target, release);
    } else {
        frame(&target, release);
        frame(&target, press(b_press, b));
    }
    submit(&handle, vec![]);
    let saved = |id| {
        handle
            .view()
            .session
            .project
            .insert(target.insert)
            .unwrap()
            .2
            .params
            .get(&id)
            .copied()
    };
    assert_eq!(
        saved(1),
        Some(1.0),
        "the first parameter must use its physical release position"
    );
    assert_eq!(handle.view().history_cursor, history + 1);
    if transfer == Transfer::OtherButtonTapped {
        frame(&target, vec![Event::PointerMoved(b_release)]);
        assert_eq!(target.bank.value(1), 1.0);
        frame(&target, vec![event(b_release, a, true)]);
        frame(&target, vec![event(b_release, a, false)]);
        frame(&target, vec![Event::PointerMoved(b_press)]);
        assert_eq!(
            target.bank.value(1),
            0.0,
            "the owner keeps its live preview after the other button releases"
        );
        submit(&handle, vec![]);
        assert_eq!(handle.view().history_cursor, history + 1);
    }
    frame(&target, vec![Event::PointerMoved(b_release)]);
    assert_eq!(
        target.bank.value(1),
        1.0,
        "the second parameter owns its live preview"
    );
    frame(&target, vec![event(b_release, b, false)]);
    submit(&handle, vec![]);
    assert_eq!((saved(1), saved(2)), (Some(1.0), Some(1.0)));
    assert_eq!(handle.view().history_cursor, history + 2);
    for expected in [(Some(1.0), Some(0.5)), (Some(0.5), None)] {
        handle
            .undo()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!((saved(1), saved(2)), expected);
    }
}

#[test]
fn tapping_the_other_button_preserves_the_parameter_number_drag() {
    use PointerButton::{Primary, Secondary};

    #[derive(Clone, Copy, Debug)]
    enum FirstMotionTap {
        Before,
        SameFrame,
        After,
    }

    let drag = |owner, timing, tap: Option<PointerButton>| {
        let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
        let target = install_with_steps(&handle, 0);
        let before = handle.view().history_cursor;
        let saved = || {
            let view = handle.view();
            view.session
                .project
                .insert(target.insert)
                .unwrap()
                .2
                .params
                .get(&1)
                .copied()
        };
        let ctx = Context::default();
        ctx.enable_accesskit();
        let mut frame = frame_controls(&ctx, &handle, egui::accesskit::Role::SpinButton);
        let start = frame(&target, vec![])[0].1.center();
        let mid = start + vec2(12.0, 0.0);
        let end = start + vec2(32.0, 0.0);
        let edge = |pos, button, pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        };
        frame(
            &target,
            vec![Event::PointerMoved(start), edge(start, owner, true)],
        );
        let peer = |pos, pressed| {
            tap.map(|other| edge(pos, other, pressed))
                .into_iter()
                .collect::<Vec<_>>()
        };
        let mut motion = vec![Event::PointerMoved(mid)];
        let frames = match timing {
            FirstMotionTap::Before => vec![peer(start, true), peer(start, false), motion],
            FirstMotionTap::SameFrame => {
                motion.extend(peer(mid, true));
                vec![motion, peer(mid, false)]
            }
            FirstMotionTap::After => vec![motion, peer(mid, true), peer(mid, false)],
        };
        let mut previews = Vec::new();
        for events in frames {
            frame(&target, events);
            previews.push(target.bank.value(0));
        }
        let first = target.bank.value(0);
        assert!(
            first > 0.5,
            "{owner:?} must preview the initial movement ({timing:?}, {tap:?})"
        );
        frame(&target, vec![Event::PointerMoved(end)]);
        let last = target.bank.value(0);
        assert!(
            last > first,
            "{owner:?} must keep previewing ({timing:?}, {tap:?})"
        );
        submit(&handle, vec![]);
        assert_eq!((saved(), handle.view().history_cursor), (None, before));

        frame(&target, vec![edge(end, owner, false)]);
        submit(&handle, vec![]);
        assert_eq!(target.bank.value(0), last);
        assert_eq!(
            (saved(), handle.view().history_cursor),
            (Some(last), before + 1)
        );
        let undone = handle.undo().recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(undone.as_deref(), Some("Set Gain 1"));
        assert_eq!((saved(), handle.view().history_cursor), (Some(0.5), before));
        previews.push(last);
        previews
    };

    for (owner, other) in [(Primary, Secondary), (Secondary, Primary)] {
        for timing in [
            FirstMotionTap::Before,
            FirstMotionTap::SameFrame,
            FirstMotionTap::After,
        ] {
            let uninterrupted = drag(owner, timing, None);
            assert_eq!(
                drag(owner, timing, Some(other)),
                uninterrupted,
                "{owner:?} drag with tap {timing:?}"
            );
        }
    }
}

#[test]
fn the_parameter_number_field_keeps_its_normal_click_and_type_edit() {
    let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
    let target = install(&handle);
    let history = handle.view().history_cursor;
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut frame = frame_controls(&ctx, &handle, egui::accesskit::Role::SpinButton);
    let pos = frame(&target, vec![])[0].1.center();
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(&target, vec![Event::PointerMoved(pos), button(true)]);
    frame(&target, vec![button(false)]);
    frame(&target, vec![]);
    let key = |key, modifiers, pressed| Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers,
    };
    frame(
        &target,
        vec![
            key(egui::Key::A, egui::Modifiers::COMMAND, true),
            key(egui::Key::A, egui::Modifiers::NONE, false),
            Event::Text("1".into()),
        ],
    );
    frame(
        &target,
        vec![key(egui::Key::Enter, egui::Modifiers::NONE, true)],
    );
    submit(&handle, vec![]);
    let view = handle.view();
    assert_eq!(view.history_cursor, history + 1);
    assert_eq!(
        view.session.project.insert(target.insert).unwrap().2.params[&1],
        1.0
    );
}

#[test]
fn same_frame_handoff_does_not_press_a_replacement_insert() {
    let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
    let old = install(&handle);
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut frame = frame_rows(&ctx, &handle);
    let rows = frame(&old, vec![]);
    let a = rows[0].1.center();
    let b = rows[1].1.center();
    let end = Pos2::new(rows[1].1.right() - 1.0, b.y);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(&old, vec![Event::PointerMoved(a), button(a, true)]);
    handle
        .undo()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let replacement = install(&handle);
    assert_eq!(old.insert, replacement.insert);
    let cursor = handle.view().history_cursor;
    // The operator released and pressed on the old bank. Its replacement
    // first appears in the pass that dispatches these two events.
    frame(
        &replacement,
        vec![button(a, false), Event::PointerMoved(b), button(b, true)],
    );
    frame(&replacement, vec![Event::PointerMoved(end)]);
    frame(&replacement, vec![button(end, false)]);
    submit(&handle, vec![]);
    assert_eq!(replacement.bank.value(1), 0.5);
    assert_eq!(handle.view().history_cursor, cursor);

    frame(&replacement, vec![Event::PointerMoved(b), button(b, true)]);
    frame(&replacement, vec![Event::PointerMoved(end)]);
    frame(&replacement, vec![button(end, false)]);
    submit(&handle, vec![]);
    assert_eq!(replacement.bank.value(1), 1.0);
    assert_eq!(handle.view().history_cursor, cursor + 1);
}

#[derive(Clone, Copy)]
enum Packet {
    WholeDragThenPress,
    ReleaseThenMotion,
}

#[test]
fn an_insert_drag_and_next_press_can_arrive_before_the_first_paint() {
    check_insert_packet(Packet::WholeDragThenPress, PointerButton::Primary, true);
}

#[test]
fn a_fine_insert_drag_can_start_after_a_complete_unpainted_drag() {
    check_insert_packet(Packet::WholeDragThenPress, PointerButton::Secondary, true);
}

#[test]
fn motion_after_release_cannot_change_the_committed_insert_value() {
    check_insert_packet(Packet::ReleaseThenMotion, PointerButton::Primary, true);
}

#[test]
fn separate_pointer_events_commit_both_insert_edits_at_their_release_positions() {
    check_insert_packet(Packet::WholeDragThenPress, PointerButton::Secondary, false);
    check_insert_packet(Packet::ReleaseThenMotion, PointerButton::Primary, false);
}

fn check_insert_packet(packet: Packet, second: PointerButton, grouped: bool) {
    let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
    let target = install(&handle);
    let cursor = handle.view().history_cursor;
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut frame = frame_rows(&ctx, &handle);
    let rows = frame(&target, vec![]);
    let a = rows[0].1;
    let b = rows[1].1;
    let left = |rail: Rect| Pos2::new(rail.left() + 1.0, rail.center().y);
    let right = |rail: Rect| Pos2::new(rail.right() - 1.0, rail.center().y);
    let edge = |pos, button, pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Default::default(),
    };

    let a_down = vec![
        Event::PointerMoved(a.center()),
        edge(a.center(), PointerButton::Primary, true),
    ];
    let a_move = vec![Event::PointerMoved(right(a))];
    let a_up = vec![edge(right(a), PointerButton::Primary, false)];
    let b_down = vec![Event::PointerMoved(left(b)), edge(left(b), second, true)];
    let mut deliver = |batches: Vec<Vec<Event>>| {
        if grouped {
            frame(&target, batches.into_iter().flatten().collect());
        } else {
            for events in batches {
                frame(&target, events);
            }
        }
    };
    match packet {
        Packet::WholeDragThenPress => deliver(vec![a_down, a_move, a_up, b_down]),
        Packet::ReleaseThenMotion => {
            deliver(vec![a_down]);
            deliver(vec![a_move]);
            deliver(vec![
                a_up,
                vec![Event::PointerMoved(left(a)), Event::PointerMoved(left(b))],
            ]);
            deliver(vec![b_down]);
        }
    }
    frame(&target, vec![Event::PointerMoved(right(b))]);
    frame(&target, vec![edge(right(b), second, false)]);
    frame(&target, vec![]);
    submit(&handle, vec![]);

    let values = || {
        let view = handle.view();
        let params = &view.session.project.insert(target.insert).unwrap().2.params;
        [params.get(&1).copied(), params.get(&2).copied()]
    };
    assert_eq!(values(), [Some(1.0), Some(1.0)]);
    assert_eq!(handle.view().history_cursor, cursor + 2);
    for (name, expected) in [
        ("Set Gain 2", [Some(1.0), Some(0.5)]),
        ("Set Gain 1", [Some(0.5), None]),
    ] {
        let undone = handle.undo().recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(undone.as_deref(), Some(name));
        assert_eq!(values(), expected);
    }
}
