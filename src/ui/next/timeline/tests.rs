use super::*;
use crate::model::{ClipId, Role};

#[test]
fn headers_agree_on_the_frame_that_selects_a_track_or_placement() {
    use crate::{
        agent,
        api::EngineApi,
        command, conductor,
        ui::next::screen_tests::{Screen, press, release},
    };
    use egui::accesskit::Toggled::{False, True};

    let (handle, _clock, _thread) =
        conductor::spawn(command::Session::default(), Box::new(|_| true));
    external_edit(
        &handle,
        serde_json::json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Loop"},
            {"cmd":"place_clip","clip":2,"start":0,"len":3840}
        ]),
    );
    let view = handle.view();
    let engine = EngineApi::default();
    let agent = agent::spawn_with(
        handle.clone(),
        engine.registry.clone(),
        agent::scripted_models(vec![], vec![]),
        agent::outside::Outside::new(None, std::env::temp_dir().join("km-timeline-headers"))
            .without_provider(),
    );
    let mut workspace = Workspace {
        handle: handle.in_epoch(view.epoch()),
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
    workspace.selection.track(TrackId(0));
    let mut window = WindowState::default();
    let screen = Screen::new(vec2(1200.0, 800.0));
    let mut draw = |events| {
        screen.frame(events, |ui| {
            show(ui, &mut window, &mut workspace, &view, 0.)
        })
    };
    for (target, expected) in [
        ("track.1.select", [False, True]),
        ("timeline.placement.0.0", [True, False]),
    ] {
        let at = draw(vec![])[target].rect.center();
        draw(press(at));
        let released = draw(release(at));
        let states = ["track.0.select", "track.1.select"].map(|id| released[id].toggled.unwrap());
        assert_eq!(states, expected, "on release of {target}");
    }
}

fn external_edit(handle: &Handle, cmds: serde_json::Value) {
    handle
        .submit(Transaction {
            author: Author::Api,
            label: "External edit".into(),
            at: At::Now,
            cmds: serde_json::from_value(cmds).unwrap(),
        })
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap()
        .unwrap();
}

#[test]
fn the_take_label_changes_when_input_will_reach_the_next_pass() {
    use crate::{
        conductor::Anchor,
        ui::next::{
            layout,
            screen_tests::{Screen, test_window},
            state::View,
        },
    };
    use std::time::{Duration, Instant};
    let mut shell = test_window(
        Default::default(),
        egui::Context::default(),
        "recording-position",
    );
    shell.window = WindowState {
        view: View::Timeline,
        ..Default::default()
    };
    let handle = shell.workspace.handle.clone();
    external_edit(
        &handle,
        serde_json::json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"arm_track","track":0,"armed":true},
            {"cmd":"set_loop_region","region":{"start":3840,"end":7680}},
            {"cmd":"record_timeline","start":{"punch_in":true,"punch_out":true}}
        ]),
    );
    let view = handle.view();
    let clock = &handle.shared().clock;
    let screen = Screen::new(vec2(1200., 800.));
    let mut draw = |at| {
        // The device has already rendered the beginning of the third pass.
        clock.set_anchor(Anchor {
            at,
            tick: 11520.,
            rate: 960.,
            end: None,
        });
        clock.set(true, 11540.);
        screen.frame(vec![], |ui| {
            layout::show(
                ui,
                &mut shell.window,
                &mut shell.workspace,
                &mut shell.projects,
                &view,
            )
        })
    };
    let before = draw(Instant::now() + Duration::from_secs(2));
    assert!(!before.contains_key("timeline.record.0.3"));
    assert_eq!(
        before["timeline.record.0.2"].label.as_deref(),
        Some("Take 2 · Recording")
    );
    let after = draw(Instant::now());
    assert_eq!(
        after["timeline.record.0.3"].label.as_deref(),
        Some("Take 3 · Recording")
    );
}

#[test]
fn remove_during_a_drag_then_undo_cannot_revive_the_gesture() {
    let source = Placement {
        clip: ClipId(6),
        start: 0,
        len: 3840,
        offset: 0,
    };
    let clip = Arc::new(Clip {
        allocation: Default::default(),
        id: source.clip,
        name: "Loop".into(),
        len: source.len,
        notes: Arc::default(),
        next_note: 1,
        audio: None,
        comp: None,
        automation: Vec::new(),
        midi: Default::default(),
    });
    let mut track = Track::new(TrackId(1), "Bass".into(), Role::Bass);
    track.clips.push(clip.clone());
    let removed = Project {
        tracks: vec![track.clone().into()],
        ..Project::default()
    };
    track.timeline.push(source);
    let restored = Project {
        tracks: vec![track.into()],
        ..Project::default()
    };
    let widget = egui::Id::unique("source");
    let ctx = egui::Context::default();
    let drag = Drag {
        clip,
        track: TrackId(1),
        original: source,
        widget,
        edit: Edit::Move,
        origin: 120.0,
    };
    let mut timeline = Timeline {
        drag: Some(drag.clone()),
        ..Timeline::default()
    };

    let next_frame = |timeline: &mut Timeline| {
        ctx.run_ui(Default::default(), |_| {
            timeline.retain_drag(&restored, &ctx)
        })
        .textures_delta
        .clear();
    };

    ctx.set_dragged_id(widget);
    timeline.retain_drag(&restored, &ctx);
    assert!(timeline.drag.is_some());
    timeline.retain_drag(&removed, &ctx);
    assert!(timeline.drag.is_none(), "removed while still held");
    ctx.stop_dragging();
    timeline.retain_drag(&removed, &ctx);
    next_frame(&mut timeline);
    assert!(timeline.drag.is_none(), "undo after release");

    timeline.drag = Some(drag);
    ctx.set_dragged_id(widget);
    ctx.stop_dragging();
    timeline.retain_drag(&restored, &ctx);
    assert!(
        timeline.drag.is_some(),
        "a normal release can commit its final position"
    );
    next_frame(&mut timeline);
    assert!(
        timeline.drag.is_none(),
        "a release outside the visible lane is discarded"
    );
}

#[test]
fn moving_and_resizing_refuse_a_replaced_placement_without_an_undo_step() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let submit = |cmds| external_edit(&handle, cmds);
    submit(json!([
        {"cmd":"add_track","name":"Bass"},
        {"cmd":"add_clip","track":0,"name":"First"},
        {"cmd":"add_clip","track":0,"name":"Second"},
        {"cmd":"place_clip","clip":1,"start":0,"len":960}
    ]));
    let track = TrackId(0);
    let mut timeline = Timeline::default();
    for edit in [Edit::Move, Edit::Resize] {
        let frame = handle.view();
        let observed = frame.session.project.tracks[0].timeline[0];
        let (_, clip) = frame.session.project.clip(observed.clip).unwrap();
        let replacement = match edit {
            Edit::Move => Placement {
                clip: ClipId(2),
                ..observed
            },
            Edit::Resize => Placement {
                len: observed.len * 2,
                ..observed
            },
        };
        // The API still supports removing whatever occupies this address.
        submit(json!([
            {"cmd":"remove_placement","track":track,"start":observed.start},
            {"cmd":"place_clip","clip":replacement.clip,"start":replacement.start,"len":replacement.len}
        ]));
        let before = handle.view();
        assert_eq!(before.session.project.tracks[0].timeline, [replacement]);

        timeline.edit(
            &handle,
            frame.epoch(),
            track,
            clip,
            observed,
            edit.apply(observed, 960.0, Snap::Ticks(960)),
        );
        let refusal = timeline
            .placement_edits
            .pop()
            .unwrap()
            .reply
            .recv_timeout(wait)
            .unwrap()
            .unwrap_err();
        assert!(refusal.to_string().contains("changed"), "{refusal}");
        let after = handle.view();
        assert_eq!(after.session, before.session);
        assert_eq!(after.history, before.history);
        assert_eq!(after.history_cursor, before.history_cursor);

        let new = edit.apply(replacement, 960.0, Snap::Ticks(960));
        let (_, clip) = before.session.project.clip(replacement.clip).unwrap();
        timeline.edit(&handle, before.epoch(), track, clip, replacement, new);
        timeline
            .placement_edits
            .pop()
            .unwrap()
            .reply
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
        let landed = handle.view();
        assert_eq!(landed.session.project.tracks[0].timeline, [new]);
        assert_eq!(landed.history_cursor, before.history_cursor + 1);
    }
}

#[test]
fn a_placement_edit_refuses_a_recreated_clip_with_the_same_id_and_contents() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let track = TrackId(0);
    external_edit(&handle, json!([{"cmd":"add_track","name":"Bass"}]));
    let add_and_place = json!([
        {"cmd":"add_clip","track":0,"name":"Loop","bars":2},
        {"cmd":"place_clip","clip":1,"start":0,"len":7680,"offset":3840}
    ]);
    external_edit(&handle, add_and_place.clone());
    let pressed = handle.view();
    let observed = pressed.session.project.tracks[0].timeline[0];
    let (_, original) = pressed.session.project.clip(observed.clip).unwrap();

    assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
    assert!(handle.view().session.project.clip(observed.clip).is_none());
    external_edit(&handle, add_and_place);
    let before = handle.view();
    let (_, replacement) = before.session.project.clip(observed.clip).unwrap();
    assert_eq!(before.epoch(), pressed.epoch());
    assert_eq!(before.session.project.tracks[0].timeline, [observed]);
    assert_eq!(original, replacement);
    assert!(!Arc::ptr_eq(original, replacement));

    let mut timeline = Timeline::default();
    for edit in [Edit::Move, Edit::Resize] {
        let new = edit.apply(observed, 3840.0, Snap::Ticks(3840));
        timeline.edit(&handle, pressed.epoch(), track, original, observed, new);
        let refusal = timeline
            .placement_edits
            .pop()
            .unwrap()
            .reply
            .recv_timeout(wait)
            .unwrap()
            .unwrap_err();
        assert!(refusal.to_string().contains("changed"), "{refusal}");
        let after = handle.view();
        assert_eq!(after.session, before.session);
        assert_eq!(after.history, before.history);
        assert_eq!(after.history_cursor, before.history_cursor);
    }

    let moved = Edit::Move.apply(observed, 3840.0, Snap::Ticks(3840));
    timeline.edit(&handle, before.epoch(), track, replacement, observed, moved);
    timeline
        .placement_edits
        .pop()
        .unwrap()
        .reply
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
    let after = handle.view();
    assert_eq!(after.session.project.tracks[0].timeline, [moved]);
    assert_eq!(after.history_cursor, before.history_cursor + 1);
}

#[test]
fn placement_replies_follow_only_the_edit_that_is_still_selected() {
    use crate::{command::Session, conductor};
    use serde_json::json;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    external_edit(
        &handle,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":0,"name":"Loop"},
            {"cmd":"place_clip","clip":1,"start":0,"len":960},
            {"cmd":"place_clip","clip":1,"start":3840,"len":960}
        ]),
    );
    let track = TrackId(0);
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    for case in [
        "unchanged",
        "other placement",
        "multiple placements",
        "edited fields",
        "refused",
    ] {
        let before = handle.view();
        let placements = &before.session.project.track(track).unwrap().timeline;
        let old = placements[0];
        let other = placements[1];
        selection.placement(track, old, false);
        timeline.follow_placement(&selection);
        let new = Placement {
            start: if case == "refused" {
                other.start
            } else {
                960 - old.start
            },
            ..old
        };
        if case == "refused" {
            // The Arrange form contains the requested position until the refusal.
            timeline.cursor = new.start;
        }
        let (_, clip) = before.session.project.clip(old.clip).unwrap();
        timeline.edit(&handle, before.epoch(), track, clip, old, new);
        // A rename commits after the move and before the window reads its receipt.
        external_edit(
            &handle,
            json!([{"cmd":"rename_clip","clip":old.clip,"name":case}]),
        );
        let after = handle.view();
        let (_, renamed) = after.session.project.clip(old.clip).unwrap();
        assert_eq!(renamed.name, case);
        assert!(!Arc::ptr_eq(clip, renamed));
        assert!(selection.has_placement(track, old));
        if case != "refused" {
            timeline.finish_placement_edits(&before, 0.0, &mut selection);
            assert!(
                selection.has_placement(track, old),
                "the frame still shows the source"
            );
            assert_eq!(timeline.placement_edits.len(), 1);
        }
        match case {
            "other placement" | "multiple placements" => {
                selection.placement(track, other, case == "multiple placements");
                timeline.follow_placement(&selection);
            }
            "edited fields" => (timeline.cursor, timeline.len) = (6000, 240),
            _ => {}
        }
        let mut window = WindowState::default();
        timeline.refresh_selection(&after, 0.0, &mut selection, &mut window);
        assert!(timeline.placement_edits.is_empty());
        let (expected, fields) = match case {
            "other placement" | "multiple placements" => (other, (other.start, other.len)),
            "edited fields" => (new, (6000, 240)),
            "refused" => {
                assert!(timeline.message.contains("overlap"), "{}", timeline.message);
                (old, (old.start, old.len))
            }
            _ => (new, (new.start, new.len)),
        };
        assert_eq!(
            selection.items,
            Items::Placements(vec![(track, expected)]),
            "{case}"
        );
        assert_eq!(timeline.placement_fields(), fields, "{case}");
    }
}

#[test]
fn a_placement_reply_keeps_the_chosen_paste_position_and_later_field_edits() {
    use crate::{command::Session, conductor};
    use serde_json::json;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    external_edit(
        &handle,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":0,"name":"Loop"},
            {"cmd":"place_clip","clip":1,"start":0,"len":960},
            {"cmd":"place_clip","clip":1,"start":7680,"len":960}
        ]),
    );
    let track = TrackId(0);
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    for (destination, later_fields) in [
        (960, None),
        (1920, Some((3840, 480))),
        (7680, None),
        (7680, Some((5760, 240))),
    ] {
        let frame = handle.view();
        let placements = &frame.session.project.track(track).unwrap().timeline;
        let old = placements[0];
        let stationary = placements[1];
        let new = Placement {
            start: destination,
            ..old
        };
        let (_, clip) = frame.session.project.clip(old.clip).unwrap();
        selection.placement(track, old, false);
        selection.choose_insertion(&frame.session.project, destination);
        (timeline.cursor, timeline.len) = (destination, old.len);
        timeline.edit(&handle, frame.epoch(), track, clip, old, new);
        external_edit(&handle, json!([{"cmd":"stop"}]));
        let after = handle.view();
        let refused = destination == stationary.start;
        let expected = if refused { old } else { new };
        assert_eq!(
            after.session.project.track(track).unwrap().timeline,
            [expected, stationary]
        );

        if let Some((tick, len)) = later_fields {
            selection.choose_insertion(&after.session.project, tick);
            (timeline.cursor, timeline.len) = (tick, len);
        }
        let chosen_cursor = selection.cursor;
        let draft = timeline.placement_fields();
        let mut window = WindowState::default();
        timeline.refresh_selection(&after, 0.0, &mut selection, &mut window);
        assert_eq!(selection.items, Items::Placements(vec![(track, expected)]));
        assert_eq!(selection.focus, Selection::Clip(track, new.clip));
        assert_eq!(selection.cursor, chosen_cursor);
        assert_eq!(timeline.message.contains("overlap"), refused);
        assert_eq!(timeline.placement_fields(), draft);
    }
}

#[test]
fn a_delayed_move_receipt_follows_a_renamed_clip_after_an_unrelated_undo() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    external_edit(
        &handle,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":0,"name":"Loop"},
            {"cmd":"place_clip","clip":1,"start":0,"len":960}
        ]),
    );
    let frame = handle.view();
    let track = TrackId(0);
    let old = frame.session.project.track(track).unwrap().timeline[0];
    let new = Placement { start: 960, ..old };
    let (_, original) = frame.session.project.clip(old.clip).unwrap();
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    selection.placement(track, old, false);
    timeline.follow_placement(&selection);
    timeline.edit(&handle, frame.epoch(), track, original, old, new);

    external_edit(
        &handle,
        json!([{"cmd":"rename_clip","clip":old.clip,"name":"Verse"}]),
    );
    let renamed_frame = handle.view();
    let (_, renamed) = renamed_frame.session.project.clip(old.clip).unwrap();
    assert!(!Arc::ptr_eq(original, renamed));
    external_edit(&handle, json!([{"cmd":"add_track","name":"Keys"}]));
    assert_eq!(handle.view().session.project.tracks.len(), 2);
    assert!(
        handle
            .undo()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_some()
    );
    let after = handle.view();
    assert_eq!(after.session.project.tracks.len(), 1);
    assert_eq!(after.session.project.track(track).unwrap().timeline, [new]);
    let (_, live) = after.session.project.clip(old.clip).unwrap();
    assert_eq!(live.name, "Verse");
    assert!(Arc::ptr_eq(renamed, live));

    let mut window = WindowState::default();
    timeline.refresh_selection(&after, 0.0, &mut selection, &mut window);
    assert_eq!(selection.items, Items::Placements(vec![(track, new)]));
    assert_eq!(timeline.placement_fields(), (960, new.len));
}

#[test]
fn a_delayed_move_receipt_cannot_follow_a_recreated_clip_at_its_destination() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let track = TrackId(0);
    external_edit(&handle, json!([{"cmd":"add_track","name":"Bass"}]));
    let create_clip = |start| {
        external_edit(
            &handle,
            json!([
                {"cmd":"add_clip","track":0,"name":"Loop"},
                {"cmd":"place_clip","clip":1,"start":start,"len":960}
            ]),
        )
    };
    create_clip(0);
    let frame = handle.view();
    let old = frame.session.project.track(track).unwrap().timeline[0];
    let new = Placement { start: 960, ..old };
    let (_, original) = frame.session.project.clip(old.clip).unwrap();
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    selection.placement(track, old, false);
    timeline.follow_placement(&selection);
    timeline.edit(&handle, frame.epoch(), track, original, old, new);

    external_edit(&handle, json!([{"cmd":"stop"}]));
    assert_eq!(
        handle.view().session.project.track(track).unwrap().timeline,
        [new]
    );
    let undo = || {
        assert!(
            handle
                .undo()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_some()
        )
    };
    undo();
    assert_eq!(
        handle.view().session.project.track(track).unwrap().timeline,
        [old]
    );
    undo();
    assert!(handle.view().session.project.clip(old.clip).is_none());
    create_clip(new.start);
    let after = handle.view();
    assert_eq!(after.epoch(), frame.epoch());
    assert_eq!(after.session.project.track(track).unwrap().timeline, [new]);
    let (_, fresh) = after.session.project.clip(new.clip).unwrap();
    assert_eq!(fresh, original);
    assert!(!Arc::ptr_eq(original, fresh));

    let mut window = WindowState::default();
    timeline.refresh_selection(&after, 0.0, &mut selection, &mut window);
    assert!(timeline.placement_edits.is_empty());
    assert_eq!(selection, EditSelection::default());
    assert_eq!(timeline.placement_fields(), (old.start, old.len));
}

#[test]
fn ruler_click_in_the_second_half_of_a_bar_stays_in_that_bar() {
    let project = Project::default();
    let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 34.0));
    let bar = project.tempo.bar_ticks();
    let axis = Scale::Timeline(project.meter()).axis(0.0, 1.0, r);
    let at = pos2(axis.x(0.75 * f64::from(bar)), r.center().y);
    let mut selection = EditSelection::default();
    let mut timeline = Timeline {
        cursor: bar * 2,
        ..Timeline::default()
    };
    let ctx = egui::Context::default();
    let mouse = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    for events in [
        vec![],
        vec![egui::Event::PointerMoved(at), mouse(true)],
        vec![mouse(false)],
    ] {
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                timeline.ruler(ui, axis, &project, &mut 1.0, &mut selection);
            },
        )
        .textures_delta
        .clear();
    }
    assert_eq!(timeline.cursor, 0);
    assert_eq!(selection.cursor, Some(Cursor::TimelineInsert(None, 0)));
}

#[test]
fn arrange_offers_the_audible_tracks_and_edit_actions_until_landing() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let submit = |at, cmds| {
        handle.submit(Transaction {
            author: Author::Api,
            at,
            label: "Edit".into(),
            cmds: serde_json::from_value(cmds).unwrap(),
        })
    };
    let timeout = Duration::from_secs(2);
    submit(
        At::Now,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":0,"name":"Pulse","launch":true},
            {"cmd":"place_clip","clip":1,"start":0,"len":960}
        ]),
    )
    .recv_timeout(timeout)
    .unwrap()
    .unwrap();
    let initial = handle.view();
    let bass = TrackId(0);
    let placed = initial.session.project.tracks[0].timeline[0];
    let mut selection = EditSelection::default();
    selection.placement(bass, placed, false);
    selection.choose_insertion(&initial.session.project, 23_040);
    let insertion = selection.cursor;
    let mut timeline = Timeline::default();

    // The conductor prepares the next bar before the playhead actually crosses it.
    handle.shared().clock.set(true, 3648.0);
    let done = submit(
        At::NextBar,
        json!([
            {"cmd":"remove_placement","track":0,"start":0},
            {"cmd":"remove_clip","clip":1},
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":2,"name":"Arpeggio"}
        ]),
    )
    .recv_timeout(timeout)
    .unwrap()
    .unwrap();
    let landing = done.landing_bar.unwrap();
    let view = handle.view();
    assert_eq!(landing, 3840);
    assert_eq!(view.session.project.tracks.len(), 2);

    let mut window = WindowState::default();
    for (tick, landed) in [(3839.9, false), (3840.0, true)] {
        timeline.refresh_selection(&view, tick, &mut selection, &mut window);
        let project = view.project_at(tick);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            timeline.placements(ui, &handle, view.epoch(), project, &mut selection)
        });
        out.textures_delta.clear();
        let tree = out.platform_output.accesskit_update.unwrap();
        let visible = |id| tree.nodes.iter().any(|(_, n)| n.author_id() == Some(id));
        assert_eq!(visible("timeline.clips.2"), landed);
        assert_eq!(visible("timeline.placement.place"), !landed);
        assert_eq!(visible("timeline.placement.edit"), !landed);
        assert_eq!(visible("timeline.placement.remove"), !landed);
        assert_eq!(selection.has_placement(bass, placed), !landed);
        assert_eq!(selection.cursor, insertion);
    }
}

#[test]
fn an_edit_keeps_the_material_where_it_sounds() {
    use crate::{command::Session, conductor};
    use serde_json::json;
    use std::time::Duration;

    let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    let wait = Duration::from_secs(2);
    let cmds = json!([
        {"cmd":"add_track","name":"Bass"},
        {"cmd":"add_clip","track":0,"name":"Loop"},
        {"cmd":"place_clip","clip":1,"start":0,"len":7680},
        {"cmd":"split_placement","track":0,"start":0,"at":1920},
        {"cmd":"remove_placement","track":0,"start":0}
    ]);
    let setup = Transaction {
        author: Author::User,
        label: "Setup".into(),
        at: At::Now,
        cmds: serde_json::from_value(cmds).unwrap(),
    };
    handle.submit(setup).recv_timeout(wait).unwrap().unwrap();
    let track = TrackId(0);
    let mut timeline = Timeline::default();
    let mut edit = |change: &dyn Fn(Placement) -> Placement| {
        let frame = handle.view();
        let old = frame.session.project.tracks[0].timeline[0];
        let (_, clip) = frame.session.project.clip(old.clip).unwrap();
        timeline.edit(&handle, frame.epoch(), track, clip, old, change(old));
        let landed = timeline
            .placement_edits
            .pop()
            .unwrap()
            .reply
            .recv_timeout(wait)
            .unwrap();
        landed.unwrap();
        let now = handle.view().session.project.tracks[0].timeline[0];
        (now.start, now.len, now.offset)
    };
    // A move keeps the offset; so does the right edge.
    assert_eq!(
        edit(&|p| Placement { start: 2880, ..p }),
        (2880, 5760, 1920)
    );
    assert_eq!(edit(&|p| Placement { len: 3840, ..p }), (2880, 3840, 1920));
    // The left edge moves the offset with the start: the notes stay put.
    let left = |by: i64| {
        move |p: Placement| Placement {
            start: (i64::from(p.start) + by) as u32,
            len: (i64::from(p.len) - by) as u32,
            ..p
        }
    };
    assert_eq!(edit(&left(480)), (3360, 3360, 2400));
    assert_eq!(edit(&left(-960)), (2400, 4320, 1440));
    // Never before the clip's own start.
    assert_eq!(edit(&left(-2000)), (400, 6320, 0));
}

#[test]
fn beat_snap_lands_only_on_beats_the_ruler_draws() {
    // 4/4, then 7/8 from bar 3 (tick 7680): its beats are eighths.
    let changes = [crate::model::MeterChange {
        bar: 3,
        num: 7,
        den: 8,
    }];
    let meter = Meter {
        num: 4,
        den: 4,
        changes: &changes,
        start: 0,
        cycle: None,
    };
    let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(3200.0, 34.0));
    let axis = Scale::Timeline(meter).axis(0.0, 1.0, r);
    let grid = super::super::clip_meter::ClipMeter::new(meter, 0);
    let drawn: Vec<f32> = (time_axis::beat_lines(axis, grid))
        .chain(time_axis::bar_lines(axis, grid).map(|(_, x)| x))
        .collect();
    for tick in (0..14_000).step_by(37) {
        let snapped = geometry::snap(f64::from(tick), Snap::Beats(meter));
        let x = axis.x(f64::from(snapped));
        assert!(
            drawn.iter().any(|d| (d - x).abs() < 0.01),
            "{tick} snaps to {snapped}, which the ruler does not draw"
        );
    }
    assert_eq!(geometry::snap(8200.0, Snap::Beats(meter)), 8160);

    // At the far end of the song, beat spacing is still measured in the visible pane.
    let far = Scale::Timeline(meter).axis(
        f64::from(u32::MAX - 30_735),
        1.0,
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 34.0)),
    );
    let bar = meter.bar_of(far.first as u64) + 1;
    let beat = meter.tick_of_bar(bar) + 480;
    assert!(time_axis::beat_lines(far, grid).any(|x| x == far.x(beat as f64)));
}

#[test]
fn a_move_stays_selected_until_its_revision_is_displayed_then_a_removal_clears_it() {
    use serde_json::json;

    let (handle, _clock, _) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    external_edit(
        &handle,
        json!([
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":0,"name":"Pulse"},
            {"cmd":"place_clip","clip":1,"start":0,"len":960}
        ]),
    );
    let before = handle.view();
    let track = &before.session.project.tracks[0];
    let old = track.timeline[0];
    let (_, clip) = before.session.project.clip(old.clip).unwrap();
    let mut timeline = Timeline::default();
    let mut selection = EditSelection::default();
    let mut window = WindowState::default();
    let moved = Placement { start: 2880, ..old };
    selection.placement(track.id, old, false);
    timeline.edit(&handle, before.epoch(), track.id, clip, old, moved);
    // A newer displayed frame can also include another writer's subsequent edit.
    external_edit(&handle, json!([{"cmd":"set_tempo","bpm":97.0}]));
    let after = handle.view();
    assert!(after.session.project.tracks[0].timeline.contains(&moved));
    for (frame, visible) in [(&before, old), (&after, moved)] {
        timeline.refresh_selection(frame, 0.0, &mut selection, &mut window);
        assert!(selection.has_placement(track.id, visible));
    }
    external_edit(
        &handle,
        json!([{"cmd":"remove_placement","track":0,"start":2880}]),
    );
    timeline.refresh_selection(&handle.view(), 0.0, &mut selection, &mut window);
    assert!(!selection.has_placement(track.id, moved));
}

#[test]
fn a_stationary_range_cannot_gain_the_track_below_its_endpoint() {
    use crate::{command::Session, conductor};
    use egui::{Context, Event, RawInput};
    use serde_json::json;

    let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
    external_edit(
        &handle,
        json!([
            {"cmd":"add_track","name":"Top"},
            {"cmd":"add_track","name":"Middle"},
            {"cmd":"add_track","name":"End"},
            {"cmd":"add_track","name":"Untouched"},
            {"cmd":"add_clip","track":2,"name":"End clip"},
            {"cmd":"place_clip","clip":4,"start":960,"len":960},
            {"cmd":"add_clip","track":3,"name":"Untouched clip"},
            {"cmd":"place_clip","clip":5,"start":960,"len":960}
        ]),
    );
    let view = handle.view();
    let project = &view.session.project;
    let frame = LaneFrame {
        project,
        view: &view,
        upcoming: None,
        handle: &handle,
        meter: project.meter(),
        grid: Snap::Ticks(240),
        agent_preview: false,
        origin: egui::Pos2::ZERO,
    };
    for shift in [false, true] {
        for landing in [false, true] {
            let ctx = Context::default();
            let mut timeline = Timeline::default();
            let mut selection = EditSelection::default();
            let mut paint = |events, preview| {
                let input = RawInput {
                    events,
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    let mut rows = Vec::new();
                    let axis = Axis {
                        first: 0.0,
                        span: 3840.0,
                        rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0)),
                    };
                    for (i, track) in project.tracks.iter().enumerate() {
                        // The preview below Middle occupies one row until it lands.
                        let row = i + usize::from(preview && i >= 2);
                        let lane = Rect::from_min_size(
                            pos2(0.0, 20.0 + 60.0 * row as f32),
                            vec2(400.0, 50.0),
                        );
                        rows.push((track.as_ref(), lane));
                        timeline.lane(
                            ui,
                            Axis { rect: lane, ..axis },
                            track,
                            &frame,
                            &mut selection,
                        );
                    }
                    timeline.finish_band(ui, axis, &rows, &frame, &mut selection);
                })
                .textures_delta
                .clear();
            };
            let button = |pos, pressed| Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers {
                    shift,
                    ..Default::default()
                },
            };
            let start = pos2(50.0, 45.0);
            let end = pos2(250.0, 225.0);
            paint(
                vec![Event::ModifiersChanged(egui::Modifiers {
                    shift,
                    ..Default::default()
                })],
                true,
            );
            paint(vec![Event::PointerMoved(start), button(start, true)], true);
            paint(vec![Event::PointerMoved(end)], true);
            paint(vec![], !landing);
            paint(vec![button(end, false)], !landing);

            if landing {
                assert_eq!(
                    selection.items,
                    Items::None,
                    "layout changed under the endpoint, shift={shift}"
                );
            } else if shift {
                let end = &project.tracks[2];
                assert_eq!(
                    selection.items,
                    Items::Placements(vec![(end.id, end.timeline[0])])
                );
            } else {
                let Items::Time { tracks, .. } = &selection.items else {
                    panic!("no time range")
                };
                assert_eq!(tracks, &[TrackId(0), TrackId(1), TrackId(2)]);
            }
        }
    }
}

mod split_join;

#[test]
fn the_displayed_punch_tracks_the_active_pass_then_returns_to_local_settings() {
    let (handle, _clock, _thread) =
        crate::conductor::spawn(crate::command::Session::default(), Box::new(|_| true));
    let timeline = Timeline {
        punch_in: true,
        punch_out: false,
        ..Default::default()
    };
    let flags = || {
        let view = handle.view();
        let options = timeline.record_options(&view);
        (options.punch_in, options.punch_out)
    };
    external_edit(
        &handle,
        serde_json::json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"arm_track","track":0,"armed":true},
            {"cmd":"set_loop_region","region":{"start":960,"end":1920}}
        ]),
    );
    assert_eq!(flags(), (true, false));
    external_edit(
        &handle,
        serde_json::json!([
            {"cmd":"record_timeline","start":{"punch_in":false,"punch_out":true}}
        ]),
    );
    assert_eq!(flags(), (false, true));
    external_edit(&handle, serde_json::json!([{"cmd":"stop"}]));
    assert_eq!(flags(), (true, false));
    external_edit(
        &handle,
        serde_json::json!([{"cmd":"set_loop_region","region":null}]),
    );
    assert_eq!(flags(), (false, false));
}
