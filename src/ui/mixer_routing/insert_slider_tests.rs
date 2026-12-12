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

/// Replace the top slider, attempt the stale gesture, then make a fresh edit.
fn check_slider(change: Change, physical: PointerButton) {
    let (handle, _ports, _events) = conductor::spawn(Default::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let submit = |cmds| {
        handle
            .submit(Transaction {
                author: Author::User,
                label: "test".into(),
                at: At::Now,
                cmds,
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap()
    };
    let publish = |insert, first: u32| {
        let bank = Arc::new(Parameters::new(
            "clap:fx".into(),
            [first, first + 1]
                .map(|id| ParamInfo {
                    id,
                    name: format!("Gain {id}"),
                    min: 0.0,
                    max: 1.0,
                    value: 0.5,
                    steps: 2,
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
    };
    let install = || {
        let strip = StripRef::Master;
        let plugin = "clap:fx";
        let done = submit(vec![Command::AddInsert {
            strip,
            plugin: plugin.into(),
            at: None,
        }]);
        let [Created::Insert(insert)] = done.created[..] else {
            panic!("expected one new insert")
        };
        publish(insert, 1)
    };
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut panel = MixerRouting::default();
    let mut frame = |target: &InsertParamTarget, events| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 300.0))),
                events,
                ..Default::default()
            },
            |ui| {
                ui.push_id(("insert", target.insert), |ui| {
                    panel.params(ui, &handle, target.clone())
                });
                panel.finish_drag(ui, &handle);
            },
        );
        output.textures_delta.clear();
        let update = output.platform_output.accesskit_update.unwrap();
        let node = update
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == egui::accesskit::Role::Slider)
            .min_by(|(_, a), (_, b)| a.bounds().unwrap().y0.total_cmp(&b.bounds().unwrap().y0))
            .unwrap();
        let b = node.1.bounds().unwrap();
        (
            node.0,
            Rect::from_min_max(
                Pos2::new(b.x0 as f32, b.y0 as f32),
                Pos2::new(b.x1 as f32, b.y1 as f32),
            ),
        )
    };
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: physical,
        pressed,
        modifiers: Default::default(),
    };

    let original = install();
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
        Change::RescanBeforePressFrame => publish(original.insert, 2),
        _ => {
            assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
            install()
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
    submit(vec![]);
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
    submit(vec![]);
    assert_eq!(handle.view().history_cursor, after.history_cursor);
    frame(&replacement, vec![button(end, false)]);
    submit(vec![]);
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
    submit(vec![]);
    assert_eq!(saved(&handle.view()), Some(0.5));
    frame(&replacement, vec![set(new_node)]);
    submit(vec![]);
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
    submit(vec![]);
    assert_eq!(saved(&handle.view()), Some(0.5));
}
