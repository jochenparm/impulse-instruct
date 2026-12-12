use super::*;

#[test]
fn the_same_empty_cell_gets_one_note_across_every_double_click_frame_boundary() {
    // The mask says which of the three gaps between down, up, down, up
    // produces a new frame. The first pair can follow an unrelated click.
    let other = pos2(180.0, 120.0);
    let at = pos2(660.0, 190.0);
    let mut control = None;
    for busy in [false, true] {
        for mask in 0..8 {
            let (h, _ports) = setup();
            let ctx = Context::default();
            ctx.enable_accesskit();
            let mut editors = Editors::default();
            let view = h.view();
            let mut paint = |events| frame(&ctx, &mut editors, &h, &view, events);
            paint(vec![]);
            let mut events = if busy { click(other) } else { Vec::new() };
            events.push(Event::PointerMoved(at));
            for edge in 0..4 {
                events.push(pointer(at, edge % 2 == 0));
                if edge == 3 || mask & (1 << edge) != 0 {
                    paint(std::mem::take(&mut events));
                }
            }
            transact(&h, vec![Command::Stop]);
            let current = h.view();
            let notes = &current.session.project.clip(ClipId(1)).unwrap().1.notes;
            assert_eq!(notes.len(), 1, "busy={busy}, mask={mask:03b}");
            let n = &notes[0];
            let written = (n.start, n.len, n.pitch);
            assert_eq!(
                written,
                *control.get_or_insert(written),
                "busy={busy}, mask={mask:03b}"
            );
        }
    }
}

#[test]
fn a_marquee_that_returns_to_its_origin_does_not_count_as_a_click() {
    let (h, _ports) = setup();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let view = h.view();
    let mut editors = Editors::default();
    let mut paint = |events| frame(&ctx, &mut editors, &h, &view, events);
    let p = pos2(340.0, 120.0);
    paint(vec![]);
    paint(vec![Event::PointerMoved(p), pointer(p, true)]);
    paint(vec![Event::PointerMoved(p + vec2(48.0, 0.0))]);
    paint(vec![Event::PointerMoved(p), pointer(p, false)]);
    paint(click(p));
    transact(&h, vec![Command::Stop]);
    assert!(
        h.view()
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .notes
            .is_empty()
    );
}

#[test]
fn pointer_pair_after_an_unrelated_click_creates_once_together_or_apart() {
    for together in [true, false] {
        let (h, _ports) = setup();
        let ctx = Context::default();
        ctx.enable_accesskit();
        let mut editors = Editors::default();
        let view = h.view();
        let mut paint = |events| frame(&ctx, &mut editors, &h, &view, events);
        paint(vec![]);
        paint(click(pos2(180.0, 120.0)));
        let pos = pos2(340.0, 120.0);
        if together {
            paint([click(pos), click(pos)].concat());
        } else {
            paint(click(pos));
            paint(click(pos));
        }
        // A third click can arrive before the first edit is painted.
        paint(click(pos));
        transact(&h, vec![Command::Stop]);
        let current = h.view();
        let notes = &current.session.project.clip(ClipId(1)).unwrap().1.notes;
        assert_eq!(notes.len(), 1, "same packet = {together}");
    }
}

#[test]
fn a_draw_does_not_follow_the_clip_number_across_undo() {
    let (h, _ports) = setup();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    editors.toggle_draw();
    let shown = h.view();
    frame(&ctx, &mut editors, &h, &shown, vec![]);
    let at = pos2(340.0, 120.0);
    frame(
        &ctx,
        &mut editors,
        &h,
        &shown,
        vec![Event::PointerMoved(at), pointer(at, true)],
    );
    h.undo()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    empty_clip(&h);
    let replacement = h.view();
    assert!(
        !shown
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .same_instance(replacement.session.project.clip(ClipId(1)).unwrap().1)
    );
    frame(&ctx, &mut editors, &h, &shown, vec![pointer(at, false)]);
    transact(&h, vec![Command::Stop]);
    let current = h.view();
    assert_eq!(current.undo, replacement.undo);
    assert!(
        current
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .notes
            .is_empty()
    );
    frame(&ctx, &mut editors, &h, &current, vec![]);
    frame(&ctx, &mut editors, &h, &current, click(at));
    transact(&h, vec![Command::Stop]);
    assert_eq!(
        h.view()
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .notes
            .len(),
        1
    );
}
