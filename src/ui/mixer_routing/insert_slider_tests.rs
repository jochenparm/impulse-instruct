use super::{InsertParamTarget, MixerRouting};
use crate::{
    command::{At, Author, Command, Created, Transaction},
    conductor,
    engine::params::Parameters,
    model::StripRef,
};
use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, vec2};
use km_ipc::wire::ParamInfo;
use std::{sync::Arc, time::Duration};

#[test]
fn a_slider_pressed_before_motion_cannot_edit_a_replacement_insert() {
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
        let bank = Arc::new(Parameters::new(
            plugin.into(),
            vec![ParamInfo {
                id: 1,
                name: "Gain".into(),
                min: 0.0,
                max: 1.0,
                value: 0.5,
                steps: 2,
                ..Default::default()
            }],
        ));
        let view = handle.view();
        let project = &view.session.project;
        handle
            .shared()
            .publish_insert_controls(project, [(insert, bank.clone())].into_iter());
        InsertParamTarget {
            epoch: view.epoch(),
            strip,
            insert,
            instance: project.insert(insert).unwrap().2.instance(),
            bank,
        }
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
            .find(|(_, n)| n.role() == egui::accesskit::Role::Slider)
            .unwrap();
        let b = node.1.bounds().unwrap();
        Rect::from_min_max(
            Pos2::new(b.x0 as f32, b.y0 as f32),
            Pos2::new(b.x1 as f32, b.y1 as f32),
        )
    };
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };

    let original = install();
    let bounds = frame(&original, vec![]);
    let thumb = bounds.center();
    let end = Pos2::new(bounds.right() - 1.0, thumb.y);
    frame(
        &original,
        vec![Event::PointerMoved(thumb), button(thumb, true)],
    );
    assert!(ctx.input(|i| i.pointer.primary_down()));
    assert_eq!(original.bank.value(0), 0.5);

    assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
    let replacement = install();
    assert_eq!(replacement.insert, original.insert);
    let before = handle.view();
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
            .get(&1)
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
    frame(&replacement, vec![button(end, false)]);
    submit(vec![]);
    let fresh = handle.view();
    assert_eq!(saved(&fresh), Some(1.0));
    assert_eq!(fresh.history_cursor, after.history_cursor + 1);
    assert_eq!(fresh.session.project.rev, after.session.project.rev + 1);
    assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
    assert_eq!(saved(&handle.view()), Some(0.5));
}
