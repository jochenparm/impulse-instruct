use super::*;

const ID: ClipId = ClipId(1);

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Name,
    Length,
    DragLength,
}

#[derive(Clone, Copy)]
enum Change {
    Replace,
    Rename,
    Resize,
    Meter,
}

fn intervene(h: &Handle, change: Change) {
    let cmd = match change {
        Change::Replace => {
            h.undo()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            empty_clip(h);
            return;
        }
        Change::Rename => Command::RenameClip {
            clip: ID,
            name: "Bridge".into(),
        },
        Change::Resize => Command::SetClipLength {
            clip: ID,
            len: 1920,
        },
        Change::Meter => Command::SetMeter { num: 3, den: 4 },
    };
    transact(h, vec![cmd]);
}

// The submission can arrive from either side of the repaint following the other edit.
fn edit(input: Input, change: Change, repaint: bool) {
    let (h, _ports) = setup();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let auditions = keyboard::Outbox::default();
    let mut fields = header::Header::default();
    let mut show = |seen: &View, events| {
        clip_frame(&ctx, &h, seen, events, None, &auditions, |ui, data| {
            fields.name(ui, data);
            fields.length(ui, data);
        })
    };
    let initial = h.view();
    let field = if input == Input::Name {
        "clip.1.name"
    } else {
        "clip.1.length"
    };
    let at = center(&show(&initial, vec![]), field);
    show(&initial, vec![Event::PointerMoved(at), pointer(at, true)]);
    let finish = if input == Input::DragLength {
        let end = at + vec2(20.0, 0.0);
        show(&initial, vec![Event::PointerMoved(end)]);
        pointer(end, false)
    } else {
        show(&initial, vec![pointer(at, false)]);
        show(&initial, vec![]);
        show(&initial, vec![Event::Text("3".into())]);
        Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    };
    intervene(&h, change);
    let fresh = h.view();
    let before = fresh.session.project.clip(ID).unwrap().1;
    if matches!(change, Change::Replace) {
        let start = initial.session.project.clip(ID).unwrap().1;
        assert!(!Arc::ptr_eq(&start.allocation, &before.allocation));
    }
    let snapshot = if repaint { &fresh } else { &initial };
    show(snapshot, vec![]);
    show(snapshot, vec![finish]);
    show(snapshot, vec![]);
    transact(&h, vec![Command::Stop]); // Drain the field edit.
    let current = h.view();
    let after = current.session.project.clip(ID).unwrap().1;
    match (input, change) {
        (Input::Length | Input::DragLength, Change::Rename) => {
            assert_eq!(after.name, before.name);
            assert_eq!(after.len, 3 * 3840);
        }
        (Input::Name, Change::Resize) => {
            assert_ne!(after.name, before.name);
            assert!(after.name.contains('3'));
            assert_eq!(after.len, before.len);
        }
        _ => {
            assert_eq!((&after.name, after.len), (&before.name, before.len));
            assert_eq!(current.session.project.rev, fresh.session.project.rev);
        }
    }
}

#[test]
fn the_displayed_clip_must_still_own_the_id_when_a_field_lands() {
    edit(Input::Name, Change::Replace, false);
    edit(Input::Length, Change::Replace, false);
}

#[test]
fn typing_respects_an_intervening_edit_of_the_same_field() {
    for repaint in [false, true] {
        edit(Input::Name, Change::Rename, repaint);
        edit(Input::Length, Change::Resize, repaint);
    }
}

#[test]
fn a_new_length_cancels_the_drag_even_if_the_header_repainted() {
    edit(Input::DragLength, Change::Resize, true);
}

#[test]
fn a_change_of_bar_size_invalidates_the_length_in_bars() {
    edit(Input::Length, Change::Meter, false);
    edit(Input::DragLength, Change::Meter, true);
}

#[test]
fn edits_of_independent_fields_can_both_land() {
    for repaint in [false, true] {
        edit(Input::Name, Change::Resize, repaint);
        edit(Input::Length, Change::Rename, repaint);
        edit(Input::DragLength, Change::Rename, repaint);
    }
}
