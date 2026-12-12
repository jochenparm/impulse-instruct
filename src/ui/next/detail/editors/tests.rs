use super::*;
use crate::{
    command::{NoteSpec, Session, digest::note_name},
    conductor::{ClockPorts, Done, View},
    ui::probe,
};
use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, pos2, vec2};
use std::time::Duration;

/// 4/4 through bar 1, then 3/8.
pub(super) fn changing_meter(origin: i64) -> ClipMeter<'static> {
    ClipMeter::new(
        crate::model::Meter {
            num: 4,
            den: 4,
            changes: &[crate::model::MeterChange {
                bar: 2,
                num: 3,
                den: 8,
            }],
            start: 0,
            cycle: None,
        },
        origin,
    )
}

#[test]
fn grid_accents_follow_the_beat_even_between_snap_lines() {
    // Clip zero is ten ticks before beat four. Bar 2 in the song starts at clip tick 970.
    let meter = changing_meter(2870);
    assert_eq!(
        meter_lines(meter, 1, 2450).collect::<Vec<_>>(),
        [
            (10, false),
            (970, true),
            (1450, false),
            (1930, false),
            (2410, true)
        ]
    );
    assert_eq!(meter_lines(meter, 1450, 1451).next(), Some((1450, false)));
}

fn transact(handle: &Handle, cmds: Vec<Command>) -> Done {
    handle
        .submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: "Edit clip".into(),
            cmds,
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap()
}

fn setup() -> (Handle, ClockPorts) {
    let (h, ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    transact(
        &h,
        vec![
            Command::AddTrack {
                name: "Keys".into(),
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
    (h, ports)
}

fn note(start: u32, len: u32, pitch: u8) -> NoteSpec {
    NoteSpec {
        start,
        len,
        pitch,
        vel: None,
        prob: None,
        ratchet: None,
        cond: None,
    }
}

fn frame(
    context: &Context,
    editors: &mut Editors,
    handle: &Handle,
    view: &View,
    events: Vec<Event>,
) -> probe::Snapshot {
    frame_with_preview(context, editors, handle, view, events, None)
}

fn frame_with_preview(
    context: &Context,
    editors: &mut Editors,
    handle: &Handle,
    view: &View,
    events: Vec<Event>,
    upcoming: Option<&Clip>,
) -> probe::Snapshot {
    clip_frame(context, handle, view, events, upcoming, |ui, data| {
        let mut zoom = 1.0;
        match editors.mode {
            Mode::Roll => editors
                .roll
                .show(ui, data, &mut editors.viewport, &mut zoom, SIXTEENTH),
            Mode::Steps => editors
                .steps
                .show(ui, data, &mut editors.viewport, &mut zoom),
            Mode::Automation => editors
                .automation
                .show(ui, data, &mut editors.viewport, &mut zoom),
        }
    })
}

fn clip_frame(
    context: &Context,
    handle: &Handle,
    view: &View,
    events: Vec<Event>,
    upcoming: Option<&Clip>,
    mut draw: impl FnMut(&mut Ui, &ClipView<'_>),
) -> probe::Snapshot {
    let (track, clip) = view.session.project.clip(ClipId(1)).unwrap();
    let data = ClipView {
        clip,
        track,
        meter: ClipMeter::new(view.session.project.meter(), 0),
        key: view.session.project.key,
        epoch: view.epoch(),
        handle,
        color: tokens::TRACKS[0].1,
        playhead: None,
        agent_preview: false,
        ghost_notes: &[],
        upcoming,
        crowded: false,
    };
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 480.0))),
        events,
        ..Default::default()
    };
    let mut output = context.run_ui(raw, |ui| draw(ui, &data));
    output.textures_delta.clear();
    let update = output.platform_output.accesskit_update.unwrap();
    probe::snapshot(0, 1.0, &update)
}

fn pointer(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn click(pos: Pos2) -> Vec<Event> {
    vec![
        Event::PointerMoved(pos),
        pointer(pos, true),
        pointer(pos, false),
    ]
}

fn node<'a>(tree: &'a probe::Snapshot, id: &str) -> &'a probe::Node {
    tree.nodes
        .iter()
        .find(|n| n.id.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("missing {id}"))
}

#[test]
fn same_frame_clicks_draw_their_own_note_and_paint_a_step() {
    let (h, _ports) = setup();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    let stale = h.view();
    frame(&ctx, &mut editors, &h, &stale, vec![]);
    let other = transact(
        &h,
        vec![Command::AddNotes {
            clip: ClipId(1),
            notes: vec![note(0, 240, 64)],
        }],
    );
    assert_eq!(other.added_note, Some(1));
    // The operator drew against a frame published before the other writer's AddNotes.
    frame(&ctx, &mut editors, &h, &stale, click(pos2(340.0, 120.0)));
    transact(&h, vec![Command::Stop]);
    let current = h.view();
    assert_eq!(
        current
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .notes
            .len(),
        2
    );
    let tree = frame(&ctx, &mut editors, &h, &current, vec![]);
    assert_eq!(node(&tree, "clip.1.note.1.select").toggled, Some(false));
    assert_eq!(node(&tree, "clip.1.note.2.select").toggled, Some(true));
    editors.mode = Mode::Steps;
    let tree = frame(&ctx, &mut editors, &h, &current, vec![]);
    let [l, t, r, b] = node(&tree, "clip.1.step.2.55").bounds.unwrap();
    frame(
        &ctx,
        &mut editors,
        &h,
        &current,
        click(pos2((l + r) as f32 / 2.0, (t + b) as f32 / 2.0)),
    );
    transact(&h, vec![Command::Stop]);
    assert!(
        h.view()
            .session
            .project
            .clip(ClipId(1))
            .unwrap()
            .1
            .notes
            .iter()
            .any(|n| n.start == 480 && n.pitch == 55)
    );
}

#[test]
fn hidden_note_end_has_no_handle_and_a_removed_resize_target_cancels_the_drag() {
    let (h, _ports) = setup();
    transact(
        &h,
        vec![Command::AddNotes {
            clip: ClipId(1),
            notes: vec![note(0, 4800, 60), note(1440, 480, 64)],
        }],
    );
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    let current = h.view();
    let tree = frame(&ctx, &mut editors, &h, &current, vec![]);
    assert!(
        tree.nodes
            .iter()
            .all(|n| n.id.as_deref() != Some("clip.1.note.1.resize"))
    );
    let [_, t, r, b] = node(&tree, "clip.1.note.1.move").bounds.unwrap();
    let p = pos2(r as f32 - 2.0, (t + b) as f32 / 2.0);
    frame(
        &ctx,
        &mut editors,
        &h,
        &current,
        vec![Event::PointerMoved(p), pointer(p, true)],
    );
    let moved = p - vec2(90.0, 20.0);
    frame(
        &ctx,
        &mut editors,
        &h,
        &current,
        vec![Event::PointerMoved(moved)],
    );
    frame(
        &ctx,
        &mut editors,
        &h,
        &current,
        vec![pointer(moved, false)],
    );
    transact(&h, vec![Command::Stop]);
    let updated = h.view();
    let moved_note = &updated.session.project.clip(ClipId(1)).unwrap().1.notes[0];
    assert!(
        moved_note.pitch > 60,
        "the visible right edge moves the note"
    );
    assert_eq!(
        moved_note.len, 4800,
        "moving a clipped note preserves its hidden tail"
    );
    let tree = frame(&ctx, &mut editors, &h, &updated, vec![]);
    let [l, t, r, b] = node(&tree, "clip.1.note.2.resize").bounds.unwrap();
    let p = pos2((l + r) as f32 / 2.0, (t + b) as f32 / 2.0);
    frame(
        &ctx,
        &mut editors,
        &h,
        &updated,
        vec![Event::PointerMoved(p), pointer(p, true)],
    );
    transact(
        &h,
        vec![Command::SetClipLength {
            clip: ClipId(1),
            len: 960,
        }],
    );
    let shrunk = h.view();
    frame(
        &ctx,
        &mut editors,
        &h,
        &shrunk,
        vec![Event::PointerMoved(moved)],
    );
    frame(&ctx, &mut editors, &h, &shrunk, vec![pointer(moved, false)]);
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

#[test]
fn automation_paints_only_the_seven_eighths_of_a_trimmed_bar() {
    use crate::model::{AutoPoint, Meter, ParamTarget};
    let (h, _ports) = setup();
    transact(
        &h,
        vec![Command::SetAutomation {
            clip: ClipId(1),
            target: ParamTarget {
                insert: None,
                id: 17,
            },
            points: vec![AutoPoint {
                tick: 0,
                value: 1.0,
            }],
        }],
    );
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut automation = automation::Automation::default();
    clip_frame(&ctx, &h, &h.view(), vec![], None, |ui, data| {
        let data = ClipView {
            meter: ClipMeter::new(
                Meter {
                    num: 7,
                    den: 8,
                    changes: &[],
                    start: 0,
                    cycle: None,
                },
                13,
            ),
            ..*data
        };
        automation.show(ui, &data, &mut Viewport::new(48), &mut 1.0);
        let lines: Vec<_> = ui.ctx().graphics(|g| {
            g.get(ui.layer_id())
                .unwrap()
                .all_entries()
                .filter_map(|s| {
                    if let egui::Shape::LineSegment {
                        points: [a, b],
                        stroke,
                    } = s.shape
                        && a.x == b.x
                        && b.y - a.y > 120.0
                    {
                        Some(stroke.color)
                    } else {
                        None
                    }
                })
                .collect()
        });
        assert_eq!(
            lines,
            [
                tokens::TEXT_MUTED,
                tokens::LINE_STRONG,
                tokens::LINE_STRONG,
                tokens::LINE_STRONG,
                tokens::LINE_STRONG,
                tokens::LINE_STRONG,
                tokens::LINE_STRONG
            ]
        );
    });
}

#[test]
fn disconnected_parameter_preview_rescales_the_graph_and_names_a_lane_removal() {
    use crate::model::{AutoPoint, ParamTarget};
    let (h, _ports) = setup();
    let target = ParamTarget {
        insert: None,
        id: 17,
    };
    let points = |a, b| {
        vec![
            AutoPoint {
                tick: 480,
                value: a,
            },
            AutoPoint {
                tick: 960,
                value: b,
            },
        ]
    };
    transact(
        &h,
        vec![Command::SetAutomation {
            clip: ClipId(1),
            target,
            points: points(0.0, 1.0),
        }],
    );
    let current = h.view();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors {
        mode: Mode::Automation,
        ..Default::default()
    };
    let baseline = frame(&ctx, &mut editors, &h, &current, vec![]);
    let top_of_mark =
        |tree: &probe::Snapshot| node(tree, "clip.1.automation.point.960").bounds.unwrap()[1];
    let mut prepared = Clip::clone(current.session.project.clip(ClipId(1)).unwrap().1);
    prepared.automation[0].points = points(5.0, 10.0);
    let scaled = frame_with_preview(&ctx, &mut editors, &h, &current, vec![], Some(&prepared));
    assert!(
        top_of_mark(&scaled) > top_of_mark(&baseline) + 100.0,
        "the current value 1 moves down to make room for the preview values"
    );
    prepared.automation.clear();
    let removed = frame_with_preview(&ctx, &mut editors, &h, &current, vec![], Some(&prepared));
    assert_eq!(
        node(&removed, "clip.1.automation.preview.remove")
            .label
            .as_deref(),
        Some("Prepared change removes this lane")
    );
}

#[test]
fn note_ghosts_follow_published_ids_and_clear_when_the_project_lands() {
    use super::ghosts::{Change, Ghosts};
    use std::sync::Arc;
    let (h, _ports) = setup();
    transact(
        &h,
        vec![Command::AddNotes {
            clip: ClipId(1),
            notes: vec![note(0, 240, 60), note(480, 240, 62), note(960, 240, 64)],
        }],
    );
    let view = h.view();
    let audible = view.session.project.clip(ClipId(1)).unwrap().1;
    let mut prepared = audible.as_ref().clone();
    let future = Arc::make_mut(&mut prepared.notes);
    future[1].vel = 42;
    future.remove(2);
    let mut new_note = future[0];
    new_note.id = 4;
    future.insert(1, new_note); // A different note can occupy exactly the same space.

    let prepared = Arc::new(prepared);
    let mut ghosts = Ghosts::default();
    ghosts.update(audible, Some(&prepared));
    assert!(
        matches!(ghosts.notes.as_slice(), [(added, Change::Add), (edit, Change::Edit), (removed, Change::Remove)]
        if added.id == 4 && edit.id == 2 && edit.vel == 42 && removed.id == 3)
    );
    ghosts.update(&prepared, Some(&prepared));
    assert!(!ghosts.clip_changed && ghosts.notes.is_empty());
    ghosts.update(&prepared, None);
    assert_eq!(ghosts.notes.len(), prepared.notes.len());
    assert!(
        ghosts
            .notes
            .iter()
            .all(|(_, change)| *change == Change::Remove)
    );
}

#[test]
fn a_step_names_its_velocity_and_chance() {
    let (h, _ports) = setup();
    transact(
        &h,
        vec![Command::AddNotes {
            clip: ClipId(1),
            notes: vec![
                NoteSpec {
                    vel: Some(64),
                    prob: Some(0.5),
                    ..note(240, 240, 55)
                },
                // A later note in the same sixteenth does not hide the first.
                note(300, 120, 55),
            ],
        }],
    );
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors {
        mode: Mode::Steps,
        ..Default::default()
    };
    let tree = frame(&ctx, &mut editors, &h, &h.view(), vec![]);
    let step = node(&tree, "clip.1.step.1.55");
    assert_eq!(step.toggled, Some(true));
    assert_eq!(
        step.label.as_deref(),
        Some("G3 step 2, velocity 64, chance 50 %")
    );
    assert_eq!(
        node(&tree, "clip.1.step.2.55").label.as_deref(),
        Some("G3 step 3")
    );
}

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

fn header_frame(
    context: &Context,
    header: &mut header::Header,
    h: &Handle,
    events: Vec<Event>,
) -> probe::Snapshot {
    clip_frame(context, h, &h.view(), events, None, |ui, data| {
        header.name(ui, data);
        header.length(ui, data);
    })
}

fn center(tree: &probe::Snapshot, id: &str) -> Pos2 {
    let [l, t, r, b] = node(tree, id).bounds.unwrap();
    pos2(((l + r) / 2.0) as f32, ((t + b) / 2.0) as f32)
}

#[test]
fn unedited_clip_header_name_preserves_an_external_rename() {
    let (h, _ports) = setup();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut header = header::Header::default();
    let tree = header_frame(&ctx, &mut header, &h, vec![]);
    let name = center(&tree, "clip.1.name");
    let length = center(&tree, "clip.1.length");
    header_frame(&ctx, &mut header, &h, click(name));
    transact(
        &h,
        vec![Command::RenameClip {
            clip: ClipId(1),
            name: "Bridge".into(),
        }],
    );
    header_frame(&ctx, &mut header, &h, vec![]);
    header_frame(&ctx, &mut header, &h, click(length));
    header_frame(&ctx, &mut header, &h, vec![]);
    transact(&h, vec![Command::Stop]); // Wait for any command queued by the header.
    assert_eq!(
        h.view().session.project.clip(ClipId(1)).unwrap().1.name,
        "Bridge"
    );
}

#[test]
fn opening_the_clip_header_preserves_a_sub_sixteenth_length() {
    let (h, _ports) = setup();
    transact(
        &h,
        vec![Command::SetClipLength {
            clip: ClipId(1),
            len: 120,
        }],
    );
    let ctx = Context::default();
    ctx.enable_accesskit();
    header_frame(&ctx, &mut header::Header::default(), &h, vec![]);
    transact(&h, vec![Command::Stop]);
    assert_eq!(h.view().session.project.clip(ClipId(1)).unwrap().1.len, 120);
}

#[test]
fn leaving_an_unedited_clip_header_length_preserves_off_grid_ticks() {
    let (h, _ports) = setup();
    transact(
        &h,
        vec![Command::SetClipLength {
            clip: ClipId(1),
            len: 1000,
        }],
    );
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut header = header::Header::default();
    let tree = header_frame(&ctx, &mut header, &h, vec![]);
    header_frame(&ctx, &mut header, &h, click(center(&tree, "clip.1.length")));
    header_frame(&ctx, &mut header, &h, vec![]);
    header_frame(&ctx, &mut header, &h, click(center(&tree, "clip.1.name")));
    header_frame(&ctx, &mut header, &h, vec![]);
    transact(&h, vec![Command::Stop]);
    assert_eq!(
        h.view().session.project.clip(ClipId(1)).unwrap().1.len,
        1000
    );
}

#[test]
fn typing_replaces_the_whole_off_grid_clip_header_length() {
    let (h, _ports) = setup();
    transact(
        &h,
        vec![
            Command::SetMeterChange {
                bar: 2,
                num: Some(3),
                den: Some(8),
            },
            Command::SetClipLength {
                clip: ClipId(1),
                len: 1000,
            },
        ],
    );
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut header = header::Header::default();
    let tree = header_frame(&ctx, &mut header, &h, vec![]);
    let at = center(&tree, "clip.1.length");
    header_frame(
        &ctx,
        &mut header,
        &h,
        vec![Event::PointerMoved(at), pointer(at, true)],
    );
    header_frame(&ctx, &mut header, &h, vec![pointer(at, false)]);
    header_frame(&ctx, &mut header, &h, vec![]);
    header_frame(&ctx, &mut header, &h, vec![Event::Text("2".into())]);
    header_frame(
        &ctx,
        &mut header,
        &h,
        vec![Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    header_frame(&ctx, &mut header, &h, vec![]);
    transact(&h, vec![Command::Stop]);
    assert_eq!(
        h.view().session.project.clip(ClipId(1)).unwrap().1.len,
        5280
    );
}

#[test]
fn stale_root_choice_preserves_the_other_writers_key() {
    stale_key_choice("scale.root.2");
}

#[test]
fn stale_mode_choice_preserves_the_other_writers_key() {
    stale_key_choice("scale.mode.dorian");
}

fn stale_key_choice(suffix: &str) {
    use crate::{model::Key, music::Scale};
    let (handle, _ports) = setup();
    let initial = Key {
        root: 9,
        scale: Scale::NaturalMinor,
    };
    let concurrent = Key {
        root: 4,
        scale: Scale::Lydian,
    };
    let set = |key| transact(&handle, vec![Command::SetKey { key: Some(key) }]);
    set(initial);
    let context = Context::default();
    context.enable_accesskit();
    let mut tools = scale::Tools::default();
    let mut show = |events| {
        clip_frame(
            &context,
            &handle,
            &handle.view(),
            events,
            None,
            |ui, data| {
                tools.poll();
                ui.horizontal(|ui| tools.show(ui, data));
                tools.feedback(ui, data);
            },
        )
    };
    let center = |snapshot: &probe::Snapshot, suffix: &str| {
        let [l, t, r, b] = node(snapshot, &format!("clip.1.{suffix}")).bounds.unwrap();
        pos2((l + r) as f32 / 2.0, (t + b) as f32 / 2.0)
    };
    let key = center(&show(vec![]), "scale.key");
    show(click(key));
    let choice = center(&show(vec![]), suffix);
    // Keep the popup open while a second writer changes both displayed fields.
    set(concurrent);
    show(click(choice));
    transact(&handle, vec![Command::Stop]); // Wait for this click to reach the conductor.
    assert_eq!(
        handle.view().session.project.key,
        Some(concurrent),
        "stale {suffix}"
    );
    let result = show(vec![]);
    assert!(
        node(&result, "clip.1.scale.error")
            .label
            .as_deref()
            .unwrap()
            .contains("key changed")
    );
}

#[test]
fn stale_draw_landing_refuses_a_single_note() {
    check_stale_pitch_gesture(PitchGesture::Note);
}

#[test]
fn stale_draw_landing_refuses_a_chord() {
    check_stale_pitch_gesture(PitchGesture::Chord);
}

#[test]
fn stale_draw_landing_refuses_a_vertical_move() {
    check_stale_pitch_gesture(PitchGesture::Move);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PitchGesture {
    Note,
    Chord,
    Move,
}

fn check_stale_pitch_gesture(action: PitchGesture) {
    use crate::{
        model::Key,
        music::{ChordQuality, Scale},
    };
    let (h, _ports) = setup();
    let set = |root| {
        transact(
            &h,
            vec![Command::SetKey {
                key: Some(Key {
                    root,
                    scale: Scale::Major,
                }),
            }],
        )
    };
    set(0);
    if action == PitchGesture::Move {
        transact(
            &h,
            vec![Command::AddNotes {
                clip: ClipId(1),
                notes: vec![note(480, 480, 60)],
            }],
        );
    }
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut editors = Editors::default();
    editors.roll.tools.chord = (action == PitchGesture::Chord).then_some(ChordQuality::Major);
    let shown = h.view();
    let before = shown
        .session
        .project
        .clip(ClipId(1))
        .unwrap()
        .1
        .notes
        .clone();
    frame(&ctx, &mut editors, &h, &shown, vec![]);
    set(11);
    let undo = h.view().undo.clone();
    let mut gesture = |view: &View| {
        let tree = frame(&ctx, &mut editors, &h, view, vec![]);
        let row = if action == PitchGesture::Move { 63 } else { 61 };
        let [_, t, _, b] = node(&tree, &format!("clip.1.roll.pitch.{row}"))
            .bounds
            .unwrap();
        let y = (t + b) as f32 / 2.0;
        if action == PitchGesture::Move {
            let [l, t, r, b] = node(&tree, "clip.1.note.1.move").bounds.unwrap();
            let from = pos2((l + r) as f32 / 2.0, (t + b) as f32 / 2.0);
            let to = pos2(from.x, y);
            for events in [
                vec![Event::PointerMoved(from), pointer(from, true)],
                vec![Event::PointerMoved(to)],
                vec![pointer(to, false)],
            ] {
                frame(&ctx, &mut editors, &h, view, events);
            }
        } else {
            frame(&ctx, &mut editors, &h, view, click(pos2(340.0, y)));
        }
        // A transport request is a barrier for the edit that the canvas just sent.
        transact(&h, vec![Command::Stop]);
        let current = h.view();
        let tree = frame(&ctx, &mut editors, &h, &current, vec![]);
        (current, tree)
    };
    let (after, tree) = gesture(&shown);
    assert_eq!(
        after.session.project.clip(ClipId(1)).unwrap().1.notes,
        before,
        "a stale pitch edit landed"
    );
    assert_eq!(after.undo, undo);
    assert!(
        node(&tree, "clip.1.draw.error")
            .label
            .as_deref()
            .unwrap()
            .contains("key changed")
    );
    let (after, _) = gesture(&after);
    let pitches: Vec<_> = after
        .session
        .project
        .clip(ClipId(1))
        .unwrap()
        .1
        .notes
        .iter()
        .map(|n| n.pitch)
        .collect();
    let expected: &[u8] = if action == PitchGesture::Move {
        &[63]
    } else if action == PitchGesture::Chord {
        &[61, 65, 68]
    } else {
        &[61]
    };
    assert_eq!(pitches, expected);
    h.undo().recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        h.view().session.project.clip(ClipId(1)).unwrap().1.notes,
        before
    );
}
