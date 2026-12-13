//! The piano-roll keyboard in real editor frames, against the MIDI request inbox.
use super::*;

/// The lowest and highest pitch rows the keyboard names.
fn pitch_range(tree: &probe::Snapshot) -> (u8, u8) {
    let pitches = tree.nodes.iter().filter_map(|n| {
        n.id.as_deref()?
            .strip_prefix("clip.1.roll.pitch.")?
            .parse()
            .ok()
    });
    (pitches.clone().min().unwrap(), pitches.max().unwrap())
}

#[test]
fn the_keyboard_scrolls_by_wheel_and_drag_and_a_press_draws_nothing() {
    let (h, _ports) = setup();
    let view = h.view();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    let tree = frame(&ctx, &mut editors, &h, &view, vec![]);
    let (low, high) = pitch_range(&tree);
    assert_eq!(low, 48);
    let keyboard = node(&tree, "clip.1.roll.keyboard");
    assert_eq!(keyboard.value, Some(format!("C3 to {}", note_name(high))));
    let keys = center(&tree, "clip.1.roll.keyboard");

    // Eight small notches of four points are two rows of sixteen.
    let notch = Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, 4.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    };
    let mut wheel = vec![Event::PointerMoved(keys)];
    wheel.extend(std::iter::repeat_n(notch, 8));
    frame(&ctx, &mut editors, &h, &view, wheel);
    let tree = frame(&ctx, &mut editors, &h, &view, vec![]);
    assert_eq!(pitch_range(&tree), (low + 2, high + 2));

    // Pulling the keys down by three and a half rows brings three higher rows in.
    let [_, t, _, b] = node(&tree, "clip.1.roll.pitch.60").bounds.unwrap();
    let row = (b - t) as f32;
    for events in [
        vec![Event::PointerMoved(keys), pointer(keys, true)],
        vec![Event::PointerMoved(keys + vec2(0.0, row))],
        vec![Event::PointerMoved(keys + vec2(0.0, row * 3.5))],
        vec![pointer(keys + vec2(0.0, row * 3.5), false)],
    ] {
        frame(&ctx, &mut editors, &h, &view, events);
    }
    let tree = frame(&ctx, &mut editors, &h, &view, vec![]);
    assert_eq!(pitch_range(&tree), (low + 5, high + 5));
    assert_eq!(editors.viewport.low, low + 5);

    // A click on a key plays it; it never draws a note.
    frame(&ctx, &mut editors, &h, &view, click(keys));
    transact(&h, vec![Command::Stop]);
    assert!(
        h.view()
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .notes
            .is_empty(),
        "a press on the keyboard drew a note"
    );
}

/// The MIDI thread's inbox, as if a sequencer client ran.
fn midi_inbox(h: &Handle) -> crossbeam_channel::Receiver<crate::midi::io::MidiRequest> {
    h.shared()
        .publish_routing(crate::midi::router::RouterStatus {
            client: Some(1),
            ..Default::default()
        });
    h.shared().take_midi_inbox().unwrap()
}

/// The auditions the inbox received since the last call: (note on, key).
fn auditioned(
    inbox: &crossbeam_channel::Receiver<crate::midi::io::MidiRequest>,
) -> Vec<(bool, u8)> {
    use crate::{midi::io::MidiRequest, model::routing::Msg};
    inbox
        .try_iter()
        .filter_map(|request| match request {
            MidiRequest::Audition { msg, .. } => match msg {
                Msg::NoteOn { key, .. } => Some((true, key)),
                Msg::NoteOff { key, .. } => Some((false, key)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The left of `pitch`'s key, where no other key shows.
fn key(tree: &probe::Snapshot, pitch: u8) -> Pos2 {
    let [l, t, _, b] = node(tree, &format!("clip.1.roll.pitch.{pitch}"))
        .bounds
        .unwrap();
    pos2(l as f32 + 2.0, ((t + b) / 2.0) as f32)
}

#[test]
fn a_quick_second_press_ends_the_first_key_and_keeps_its_own_until_release() {
    let (h, _ports) = setup();
    let inbox = midi_inbox(&h);
    let view = h.view();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    let tree = frame(&ctx, &mut editors, &h, &view, vec![]);
    let c = key(&tree, 60);
    // Another key, then the same key again, each released and pressed in one frame.
    for (second, pitch) in [(key(&tree, 62), 62), (c, 60)] {
        frame(
            &ctx,
            &mut editors,
            &h,
            &view,
            vec![Event::PointerMoved(c), pointer(c, true)],
        );
        frame(&ctx, &mut editors, &h, &view, vec![]);
        assert_eq!(auditioned(&inbox), [(true, 60)]);
        let handoff = vec![
            pointer(c, false),
            Event::PointerMoved(second),
            pointer(second, true),
        ];
        frame(&ctx, &mut editors, &h, &view, handoff);
        frame(&ctx, &mut editors, &h, &view, vec![]);
        assert_eq!(auditioned(&inbox), [(false, 60), (true, pitch)]);
        frame(&ctx, &mut editors, &h, &view, vec![pointer(second, false)]);
        assert_eq!(auditioned(&inbox), [(false, pitch)], "the release ends it");
    }
}

#[test]
fn a_release_waits_out_a_full_midi_queue_and_outlives_its_editor() {
    let (h, _ports) = setup();
    let inbox = midi_inbox(&h);
    let view = h.view();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    let c = key(&frame(&ctx, &mut editors, &h, &view, vec![]), 60);
    let fill = || while h.shared().midi(crate::midi::io::MidiRequest::Panic).is_ok() {};

    // Released by the pointer while the queue is full.
    frame(
        &ctx,
        &mut editors,
        &h,
        &view,
        vec![Event::PointerMoved(c), pointer(c, true)],
    );
    assert_eq!(auditioned(&inbox), [(true, 60)]);
    fill();
    frame(&ctx, &mut editors, &h, &view, vec![pointer(c, false)]);
    assert!(editors.finish(h.shared()), "the release waits");
    assert_eq!(auditioned(&inbox), [], "the queue was full");
    assert!(!editors.finish(h.shared()));
    assert_eq!(auditioned(&inbox), [(false, 60)]);

    // Ended by hiding Detail while the queue is full, then the editor goes. The keys
    // were not drawn in the frame above, so they are drawn before the press.
    frame(&ctx, &mut editors, &h, &view, vec![]);
    frame(&ctx, &mut editors, &h, &view, vec![pointer(c, true)]);
    assert!(!editors.finish(h.shared()));
    assert_eq!(auditioned(&inbox), [(true, 60)]);
    fill();
    assert!(editors.finish(h.shared()), "a frame without the keyboard");
    editors = Editors {
        auditions: editors.auditions.clone(),
        ..Default::default()
    };
    assert_eq!(auditioned(&inbox), []);
    assert!(!editors.finish(h.shared()));
    assert_eq!(auditioned(&inbox), [(false, 60)]);
}

// The gate's reuse fixture (#372): a press stays with the track it was aimed at.

fn gate_keyboard_reuse(replace: bool) {
    use crate::{
        agent,
        api::EngineApi,
        midi::{io::MidiRequest, router::RouterStatus},
        model::routing::Msg,
        ui::next::Selection,
    };
    use std::sync::Arc;
    let (h, _ports) = setup();
    let inbox = h.shared().take_midi_inbox().unwrap();
    h.shared().publish_routing(RouterStatus {
        client: Some(1),
        ..Default::default()
    });
    let shown = h.view();
    let engine = EngineApi::default();
    let data = std::env::temp_dir().join(format!("km-gate-key-{}", std::process::id()));
    let agent = agent::spawn_with(
        h.clone(),
        engine.registry.clone(),
        agent::scripted_models(vec![], vec![]),
        agent::outside::Outside::new(None, data).without_provider(),
    );
    let mut w = Workspace {
        handle: h.in_epoch(shown.epoch()),
        engine,
        agent,
        selection: Default::default(),
        groups: Default::default(),
        clipboard: Default::default(),
        gallery: Default::default(),
        studio: Default::default(),
        timeline: Default::default(),
        browser: Default::default(),
        editors: Default::default(),
        devices: Default::default(),
        band: Default::default(),
    };
    w.selection.focus = Selection::Clip(TrackId(0), ClipId(1));
    let mut win = WindowState::default();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut draw = |view: &View, events| {
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                events,
                ..Default::default()
            },
            |ui| crate::ui::next::detail::show(ui, &mut win, &mut w, view),
        );
        out.textures_delta.clear();
        w.editors.finish(h.shared());
        probe::snapshot(0, 1.0, &out.platform_output.accesskit_update.unwrap())
    };
    draw(&shown, vec![]);
    let key = "clip.1.roll.pitch.60";
    let p = center(&draw(&shown, vec![]), key);
    if replace {
        h.undo()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(h.view().session.project.tracks.is_empty());
        transact(
            &h,
            vec![
                Command::AddTrack {
                    name: "Replacement".into(),
                    role: None,
                },
                Command::AddClip {
                    track: TrackId(0),
                    name: None,
                    bars: Some(2),
                    notes: None,
                    launch: None,
                },
            ],
        );
    }
    let current = h.view();
    assert_eq!(shown.epoch(), current.epoch());
    let to = &current
        .session
        .project
        .clip(ClipId(1))
        .unwrap()
        .0
        .allocation;
    assert_eq!(
        Arc::ptr_eq(
            &shown.session.project.clip(ClipId(1)).unwrap().0.allocation,
            to
        ),
        !replace
    );
    let events = || {
        inbox
            .try_iter()
            .map(|r| match r {
                MidiRequest::Audition { epoch, track, msg } => {
                    assert_eq!(epoch, current.epoch());
                    assert!(Arc::ptr_eq(to, &track));
                    match msg {
                        Msg::NoteOn { key, .. } => ("on", key),
                        Msg::NoteOff { key, .. } => ("off", key),
                        _ => unreachable!(),
                    }
                }
                _ => panic!("other request {r:?}"),
            })
            .collect::<Vec<_>>()
    };
    draw(&current, vec![Event::PointerMoved(p), pointer(p, true)]);
    draw(&current, vec![pointer(p, false)]);
    let cross = events();
    let q = center(&draw(&current, vec![]), key);
    assert_eq!(p, q);
    draw(&current, vec![Event::PointerMoved(q), pointer(q, true)]);
    draw(&current, vec![pointer(q, false)]);
    let fresh = events();
    eprintln!("keyboard replacement={replace}, first={cross:?}, fresh={fresh:?}");
    assert_eq!(fresh, [("on", 60), ("off", 60)]);
    if replace {
        assert!(cross.is_empty(), "old press played the replacement");
    } else {
        assert_eq!(cross, fresh);
    }
}
#[test]
fn gate_keyboard_press_same() {
    gate_keyboard_reuse(false)
}
#[test]
fn gate_keyboard_press_replacement() {
    gate_keyboard_reuse(true)
}

#[test]
fn gate_311_release_handoff_one_vacancy_at_a_time() {
    let (h, _ports) = setup();
    let inbox = midi_inbox(&h);
    let view = h.view();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut ed = Editors::default();
    let tree = frame(&ctx, &mut ed, &h, &view, vec![]);
    let c = key(&tree, 60);
    let d = key(&tree, 62);
    frame(
        &ctx,
        &mut ed,
        &h,
        &view,
        vec![Event::PointerMoved(c), pointer(c, true)],
    );
    assert_eq!(auditioned(&inbox), [(true, 60)]);
    while h.shared().midi(crate::midi::io::MidiRequest::Panic).is_ok() {}
    frame(
        &ctx,
        &mut ed,
        &h,
        &view,
        vec![pointer(c, false), Event::PointerMoved(d), pointer(d, true)],
    );
    assert!(ed.finish(h.shared()));
    assert!(inbox.try_recv().is_ok());
    frame(&ctx, &mut ed, &h, &view, vec![pointer(d, false)]);
    assert!(ed.finish(h.shared()));
    assert_eq!(auditioned(&inbox), [(false, 60)]);
    assert!(!ed.finish(h.shared()));
    assert_eq!(auditioned(&inbox), [(true, 62), (false, 62)]);
    assert!(!ed.finish(h.shared()));
    assert!(auditioned(&inbox).is_empty());
}

fn gate_batch(wheel_after: bool) {
    let (h, _ports) = setup();
    let inbox = midi_inbox(&h);
    let view = h.view();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut ed = Editors::default();
    let tree = frame(&ctx, &mut ed, &h, &view, vec![]);
    let c = key(&tree, 60);
    let wheel = Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0., 4.),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    };
    let mut events = vec![Event::PointerMoved(c), pointer(c, true)];
    if wheel_after {
        events.extend(std::iter::repeat_n(wheel.clone(), 8));
    }
    let first = frame(&ctx, &mut ed, &h, &view, events);
    let on = auditioned(&inbox);
    let mut events = vec![];
    if !wheel_after {
        events.extend(std::iter::repeat_n(wheel, 8));
    }
    let next = frame(&ctx, &mut ed, &h, &view, events);
    frame(&ctx, &mut ed, &h, &view, vec![pointer(c, false)]);
    let off = auditioned(&inbox);
    eprintln!(
        "press first, wheel batched={wheel_after}: {:?} -> {:?} -> {:?}, {on:?} {off:?}",
        pitch_range(&tree),
        pitch_range(&first),
        pitch_range(&next)
    );
    assert_eq!(pitch_range(&next).0, pitch_range(&tree).0 + 2);
    frame(&ctx, &mut ed, &h, &view, vec![pointer(c, true)]);
    let next_on = auditioned(&inbox);
    frame(&ctx, &mut ed, &h, &view, vec![pointer(c, false)]);
    assert_eq!(next_on, [(true, 62)]);
    assert_eq!(auditioned(&inbox), [(false, 62)]);
    assert_eq!(on, [(true, 60)], "press preceded the wheel");
    assert_eq!(off, [(false, 60)]);
}
#[test]
fn gate_311_press_before_wheel_same_frame() {
    gate_batch(true);
}
#[test]
fn gate_311_press_before_wheel_distinct_frames() {
    gate_batch(false);
}

#[test]
fn gate_311_folded_changed_at_press() {
    use crate::{model::Key, music::Scale};
    let (h, _ports) = setup();
    let inbox = midi_inbox(&h);
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut ed = Editors::default();
    let set = |scale| {
        transact(
            &h,
            vec![Command::SetKey {
                key: Some(Key { root: 0, scale }),
            }],
        )
    };
    set(Scale::Major);
    ed.roll.tools.folded = true;
    frame(&ctx, &mut ed, &h, &h.view(), vec![]);
    let tree = frame(&ctx, &mut ed, &h, &h.view(), vec![]);
    let e = key(&tree, 64);
    let down = || vec![Event::PointerMoved(e), pointer(e, true)];
    let up = || vec![pointer(e, false)];
    frame(&ctx, &mut ed, &h, &h.view(), down());
    frame(&ctx, &mut ed, &h, &h.view(), up());
    let control = auditioned(&inbox);
    assert_eq!(control, [(true, 64), (false, 64)]);
    set(Scale::NaturalMinor);
    let next = frame(&ctx, &mut ed, &h, &h.view(), down());
    frame(&ctx, &mut ed, &h, &h.view(), up());
    let changed = auditioned(&inbox);
    let eb = key(&next, 63);
    assert_eq!(e, eb);
    frame(&ctx, &mut ed, &h, &h.view(), down());
    frame(&ctx, &mut ed, &h, &h.view(), up());
    let fresh = auditioned(&inbox);
    eprintln!(
        "folded, same position {:?}, initial {:?}, changed {:?}, fresh {:?}",
        e, control, changed, fresh
    );
    assert_eq!(fresh, [(true, 63), (false, 63)]);
    assert!(
        changed == control || changed.is_empty(),
        "a stale press was interpreted on the next scale"
    );
}
