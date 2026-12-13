use super::*;
use crate::ui::next::screen_tests::test_window;
use crate::{
    command::{Session, apply_tx},
    model::{InsertId, Placement, StripRef},
};
use std::collections::BTreeSet;

const TRACK: TrackId = TrackId(0);
const CLIP: ClipId = ClipId(1);

fn apply(s: Session, cmds: Vec<Command>) -> Session {
    apply_tx(
        s,
        &Transaction {
            at: At::Now,
            author: Author::User,
            label: "Edit".into(),
            cmds,
        },
        0,
    )
    .unwrap()
    .session
}
fn source() -> Session {
    apply(
        Session::default(),
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::AddClip {
                track: TRACK,
                name: Some("Phrase".into()),
                bars: Some(1),
                launch: None,
                notes: Some(vec![
                    NoteSpec {
                        start: 240,
                        len: 200,
                        pitch: 52,
                        vel: Some(72),
                        prob: Some(0.5),
                        ratchet: Some(2),
                        cond: None,
                    },
                    NoteSpec {
                        start: 720,
                        len: 300,
                        pitch: 57,
                        vel: None,
                        prob: None,
                        ratchet: None,
                        cond: None,
                    },
                ]),
            },
            Command::AddInsert {
                strip: StripRef::Track { track: TRACK },
                plugin: "clap:delay".into(),
                at: None,
            },
            Command::SetAutomation {
                allow_tail: false,
                clip: CLIP,
                target: ParamTarget {
                    insert: Some(InsertId(2)),
                    id: 7,
                },
                points: vec![
                    AutoPoint {
                        tick: 120,
                        value: 0.25,
                    },
                    AutoPoint {
                        tick: 480,
                        value: 0.75,
                    },
                ],
            },
            Command::PlaceClip {
                clip: CLIP,
                start: 480,
                len: 960,
                offset: Some(120),
            },
            Command::PlaceClip {
                clip: CLIP,
                start: 1920,
                len: 480,
                offset: None,
            },
        ],
    )
}

#[test]
fn copying_the_surviving_placement_keeps_the_pending_selection_intact() {
    let source = source();
    let placements = source.project.tracks[0].timeline.to_vec();
    let mut clipboard = Clipboard::default();
    let mut selected = EditSelection::default();
    selected.notes(TRACK, CLIP, 0, [1].into());
    assert!(clipboard.copy_at(&source.project, &selected));
    let displayed = apply(
        source,
        vec![Command::remove_observed_placement(TRACK, placements[1])],
    );
    selected.placements(placements.iter().map(|&p| (TRACK, p)).collect(), false);
    assert!(can_copy(&displayed.project, &selected));
    assert!(clipboard.copy_at(&displayed.project, &selected));
    assert!(
        matches!(clipboard.payload.as_deref(), Some(Payload::Clips { entries, .. })
        if entries.len() == 1 && matches!(entries[0].location, Location::Timeline { start: 0, len: 960, offset: 120 }))
    );
    assert!(placements.iter().all(|&p| selected.has_placement(TRACK, p)));
}

#[test]
fn pasting_an_intersection_keeps_relative_silence_offsets_and_shared_material() {
    let source = source();
    let mut selected = EditSelection::default();
    selected.time(vec![TRACK], 720, 2160);
    let copied = Payload::copy(&source.project, &selected.items).unwrap();
    selected.timeline_cursor(TRACK, 3840);
    let cmds = copied.plan(&source.project, &selected).unwrap();
    let p = apply(source.clone(), cmds).project;
    let track = p.track(TRACK).unwrap();
    let pasted = &track.timeline[2..];
    let id = track.clips.last().unwrap().id;
    assert_ne!(id, CLIP);
    assert_eq!(
        pasted,
        [
            Placement {
                clip: id,
                start: 3840,
                len: 720,
                offset: 360
            },
            Placement {
                clip: id,
                start: 5040,
                len: 240,
                offset: 0
            }
        ]
    );
    assert_eq!(
        track.clips.last().unwrap().automation,
        source.project.clip(CLIP).unwrap().1.automation
    );

    // In a fresh track the insert is re-created and the lane follows its new numeric ID.
    selected.clear();
    let dest = apply(
        Session::default(),
        vec![
            Command::AddScene { name: "One".into() },
            Command::AddScene { name: "Two".into() },
        ],
    );
    let cmds = copied.plan(&dest.project, &selected).unwrap();
    let fresh = apply(dest, cmds).project;
    let added = &fresh.tracks[0];
    assert_ne!(added.inserts[0].id, InsertId(2));
    assert_eq!(
        added.clips[0].automation[0].target.insert,
        Some(added.inserts[0].id)
    );
}

#[test]
fn pasting_a_shortened_clip_keeps_later_device_automation() {
    let src = apply(
        source(),
        vec![Command::SetClipLength {
            clip: CLIP,
            len: 480,
        }],
    );
    let mut selection = EditSelection::default();
    selection.time(vec![TRACK], 480, 960);
    let copied = Payload::copy(&src.project, &selection.items).unwrap();
    selection.timeline_cursor(TRACK, 3840);
    let pasted = apply(src.clone(), copied.plan(&src.project, &selection).unwrap());
    let clip = pasted.project.tracks[0].clips.last().unwrap();
    assert_ne!(clip.id, CLIP);
    assert_eq!(clip.len, 480);
    assert_eq!(
        clip.automation,
        src.project.clip(CLIP).unwrap().1.automation
    );
}

#[test]
fn pasting_onto_a_new_track_keeps_midi_effects_before_the_instrument() {
    let source = apply(
        source(),
        vec![Command::AddMidiEffect {
            track: TRACK,
            plugin: "clap:octave".into(),
            at: None,
        }],
    );
    let mut selected = EditSelection::default();
    selected.time(vec![TRACK], 720, 2160);
    let copied = Payload::copy(&source.project, &selected.items).unwrap();
    selected.clear();
    let dest = Session::default();
    let cmds = copied.plan(&dest.project, &selected).unwrap();
    let fresh = apply(dest, cmds).project;
    let added = &fresh.tracks[0];
    assert!(added.inserts[0].midi_effect);
    assert_eq!(added.inserts[0].plugin, "clap:octave");
    assert!(!added.inserts[1].midi_effect);
    assert_eq!(
        added.clips[0].automation[0].target.insert,
        Some(added.inserts[1].id)
    );
}

#[test]
fn pasting_points_keeps_the_hidden_tail_without_extending_to_it() {
    let src = apply(
        source(),
        vec![Command::SetClipLength {
            clip: CLIP,
            len: 360,
        }],
    );
    let target = src.project.clip(CLIP).unwrap().1.automation[0].target;
    for (tick, len) in [(240, 360), (400, 401)] {
        let mut selection = EditSelection::default();
        selection.points(TRACK, CLIP, target, tick, BTreeSet::from([120]));
        let points = Payload::copy(&src.project, &selection.items).unwrap();
        let pasted = apply(src.clone(), points.plan(&src.project, &selection).unwrap());
        let clip = pasted.project.clip(CLIP).unwrap().1;
        assert_eq!(clip.len, len);
        assert_eq!(
            clip.automation[0]
                .points
                .iter()
                .map(|p| (p.tick, p.value))
                .collect::<Vec<_>>(),
            [(120, 0.25), (tick, 0.25), (480, 0.75)]
        );
    }
}

#[test]
fn a_shortened_import_pastes_both_clips_and_points_across_the_length_limit() {
    use crate::command::MAX_CLIP_TICKS;
    // A 66-bar MIDI file can hold points beyond the editor's resize limit.
    let data = "TVRoZAAAAAYAAAABA8BNVHJrAAAAFgCQPGB4gDwAj7oQkD5geIA+AAD/LwA=";
    for last in [MAX_CLIP_TICKS - 1, MAX_CLIP_TICKS, MAX_CLIP_TICKS + 960] {
        let src = apply(
            Session::default(),
            serde_json::from_value(serde_json::json!([
                {"cmd":"import_midi","data":data},
                {"cmd":"add_insert","strip":{"kind":"track","track":0},"plugin":"clap:delay"},
                {"cmd":"set_automation","clip":1,"target":{"insert":2,"id":7},"points":[
                    {"tick":120,"value":0.25},{"tick":last,"value":0.75}
                ]},
                {"cmd":"set_clip_length","clip":1,"len":480}
            ]))
            .unwrap(),
        );
        let target = src.project.clip(CLIP).unwrap().1.automation[0].target;
        let end = src.project.tracks[0].timeline[0].end();
        assert_eq!(end, 66 * 3840);
        let mut s = EditSelection::default();
        s.time(vec![TRACK], 0, 480);
        let whole = Payload::copy(&src.project, &s.items).unwrap();
        s.timeline_cursor(TRACK, u64::from(end));
        let pasted = apply(src.clone(), whole.plan(&src.project, &s).unwrap());
        let copy = pasted.project.tracks[0].clips.last().unwrap();
        assert_ne!(copy.id, CLIP);
        assert_eq!(copy.len, 480);
        assert_eq!(
            copy.automation,
            src.project.clip(CLIP).unwrap().1.automation
        );

        s.points(TRACK, CLIP, target, 240, BTreeSet::from([120]));
        let points = Payload::copy(&src.project, &s.items).unwrap();
        let edited = apply(src.clone(), points.plan(&src.project, &s).unwrap());
        let clip = edited.project.clip(CLIP).unwrap().1;
        assert_eq!(clip.len, 480);
        assert_eq!(
            clip.automation[0]
                .points
                .iter()
                .map(|p| p.tick)
                .collect::<Vec<_>>(),
            [120, 240, last]
        );
    }
}

#[test]
fn note_and_point_pastes_shift_material_preserve_neighbours_and_respect_locks() {
    let s = source();
    let mut selected = EditSelection::default();
    selected.notes(TRACK, CLIP, 1200, BTreeSet::from([1, 2]));
    let notes = Payload::copy(&s.project, &selected.items).unwrap();
    let copied = apply(s.clone(), notes.plan(&s.project, &selected).unwrap());
    let ns = &copied.project.clip(CLIP).unwrap().1.notes;
    assert_eq!(
        (
            ns[2].start,
            ns[2].pitch,
            ns[2].vel,
            ns[2].prob,
            ns[2].ratchet
        ),
        (1200, 52, 72, 0.5, 2)
    );
    assert_eq!(ns[3].start, 1680);
    let target = ParamTarget {
        insert: Some(InsertId(2)),
        id: 7,
    };
    selected.points(TRACK, CLIP, target, 960, BTreeSet::from([120, 480]));
    let points = Payload::copy(&s.project, &selected.items).unwrap();
    let p = apply(s.clone(), points.plan(&s.project, &selected).unwrap()).project;
    assert_eq!(
        p.clip(CLIP).unwrap().1.automation[0]
            .points
            .iter()
            .map(|p| (p.tick, p.value))
            .collect::<Vec<_>>(),
        [(120, 0.25), (480, 0.75), (960, 0.25), (1320, 0.75)]
    );
    for target in [LockTarget::Clip(CLIP), LockTarget::Track(TRACK)] {
        let locked = apply(s.clone(), vec![Command::Lock { target }]);
        assert!(points.plan(&locked.project, &selected).is_none());
        assert!(notes.plan(&locked.project, &selected).is_none());
    }
}

#[test]
fn menu_paste_rechecks_relative_destinations_and_allocates_from_the_current_project() {
    use crate::{conductor, model::SceneId, ui::next::selection::Cell};

    let pressed = apply(
        Session::default(),
        serde_json::from_value(serde_json::json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse"},
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":2,"name":"Root"},
            {"cmd":"add_scene","name":"Verse"},
            {"cmd":"add_scene","name":"Chorus"},
            {"cmd":"set_scene_clip","track":0,"scene":4,"clip":1},
            {"cmd":"set_scene_clip","track":2,"scene":5,"clip":3}
        ]))
        .unwrap(),
    );
    let first = Cell {
        track: TRACK,
        scene: Some(SceneId(4)),
        clip: CLIP,
    };
    let second = Cell {
        track: TrackId(2),
        scene: Some(SceneId(5)),
        clip: ClipId(3),
    };
    let mut selection = EditSelection::default();
    selection.cells(vec![first, second], false);
    let mut clipboard = Clipboard::default();
    assert!(clipboard.copy_at(&pressed.project, &selection));
    selection.cell(first, false);

    // Recreating the other destination with the same IDs and contents cannot retarget the menu.
    let payload = clipboard.payload.as_ref().unwrap();
    let mut replaced_track = pressed.project.clone();
    replaced_track.tracks[1] = Arc::new((*replaced_track.tracks[1]).clone());
    assert!(!payload.same_destinations(&pressed.project, &replaced_track, &selection));
    let mut replaced_scene = pressed.project.clone();
    replaced_scene.scenes[1] = Arc::new((*replaced_scene.scenes[1]).clone());
    assert!(!payload.same_destinations(&pressed.project, &replaced_scene, &selection));

    let current = apply(
        pressed.clone(),
        vec![Command::AddTrack {
            name: "Unrelated".into(),
            role: None,
        }],
    );
    let first_new = current.project.next_id;
    let (handle, _clock, _) = conductor::spawn(current, Box::new(|_| true));
    let view = handle.view();
    assert!(clipboard.paste_at(
        &handle,
        view.epoch(),
        &view.session.project,
        &selection,
        Some(&pressed.project)
    ));
    clipboard
        .pending
        .pop()
        .unwrap()
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let pasted = handle.view();
    assert_eq!(
        pasted.session.project.scenes[0].clips[&first.track],
        ClipId(first_new)
    );
    assert_eq!(
        pasted.session.project.scenes[1].clips[&second.track],
        ClipId(first_new + 1)
    );
}

#[test]
fn paste_refuses_a_later_lock_and_another_project_even_with_reused_ids() {
    let source = source();
    let (handle, _ports, _worker) = crate::conductor::spawn(source.clone(), Box::new(|_| true));
    let before = handle.view();
    let mut selection = EditSelection::default();
    selection.notes(TRACK, CLIP, 1600, BTreeSet::from([1]));
    let p = &before.session.project;
    let cmds = Payload::copy(p, &selection.items)
        .unwrap()
        .plan(p, &selection)
        .unwrap();
    let timeout = std::time::Duration::from_secs(2);
    handle
        .submit(Transaction {
            author: Author::User,
            at: At::Now,
            label: "Lock".into(),
            cmds: vec![Command::Lock {
                target: LockTarget::Clip(CLIP),
            }],
        })
        .recv_timeout(timeout)
        .unwrap()
        .unwrap();
    let result = submit_edit(&handle, before.epoch(), p, cmds.clone(), PASTE)
        .recv_timeout(timeout)
        .unwrap();
    assert!(result.is_err());
    assert_eq!(handle.view().undo.as_deref(), Some("Lock"));
    handle
        .open(source, vec![], Author::User, "Replace")
        .recv_timeout(timeout)
        .unwrap();
    let result = submit_edit(&handle, before.epoch(), p, cmds, PASTE)
        .recv_timeout(timeout)
        .unwrap();
    assert!(result.is_err());
    assert_eq!(
        handle
            .view()
            .session
            .project
            .clip(CLIP)
            .unwrap()
            .1
            .notes
            .len(),
        2
    );
}

#[test]
fn copying_a_time_range_keeps_the_pass_of_a_conditional_note() {
    let source = apply(Session::default(), serde_json::from_value(serde_json::json!([
        {"cmd":"add_track","name":"Bass"},
        {"cmd":"add_clip","track":0,"notes":[{"start":0,"len":60,"pitch":42,"cond":{"a":2,"b":2}}]},
        {"cmd":"place_clip","clip":1,"start":0,"len":7680}
    ])).unwrap());
    let mut selection = EditSelection::default();
    selection.time(vec![TRACK], 3840, 7680);
    let copied = Payload::copy(&source.project, &selection.items).unwrap();
    selection.timeline_cursor(TRACK, 7680);
    let pasted = apply(
        source.clone(),
        copied.plan(&source.project, &selection).unwrap(),
    );
    let placement = pasted.project.tracks[0].timeline.last().unwrap();
    let clip = pasted.project.clip(placement.clip).unwrap().1;
    assert_eq!(placement.offset, clip.len);
    assert!(!clip.notes[0].cond.plays(0));
    assert!(
        clip.notes[0]
            .cond
            .plays(u64::from(placement.offset / clip.len))
    );
}

#[test]
fn copying_a_time_range_refuses_an_unrepresentable_trimmed_offset() {
    let source = apply(
        source(),
        vec![Command::PlaceClip {
            clip: CLIP,
            start: 3840,
            len: 1920,
            offset: Some(u32::MAX - 480),
        }],
    );
    let mut selection = EditSelection::default();
    selection.time(vec![TRACK], 4320, 5760);
    let exact = Payload::copy(&source.project, &selection.items).unwrap();
    selection.timeline_cursor(TRACK, 7680);
    let pasted = apply(
        source.clone(),
        exact.plan(&source.project, &selection).unwrap(),
    );
    assert_eq!(
        pasted.project.tracks[0].timeline.last().unwrap().offset,
        u32::MAX
    );
    selection.time(vec![TRACK], 4321, 5760);
    assert!(Payload::copy(&source.project, &selection.items).is_none());
}

#[test]
fn copying_after_a_scene_slot_changes_uses_only_the_surviving_selection() {
    use crate::{model::SceneId, ui::next::selection::Cell};
    use serde_json::json;

    let source = apply(
        Session::default(),
        serde_json::from_value(json!([
            {"cmd": "add_track","name":"Bass"},
            {"cmd": "add_clip","track":0,"name":"Old"},
            {"cmd": "add_clip","track":0,"name":"Survivor"},
            {"cmd": "add_scene","name":"Intro"},
            {"cmd": "add_scene","name":"Verse"},
            {"cmd": "set_scene_clip","track":0,"scene":3,"clip":1},
            {"cmd": "set_scene_clip","track":0,"scene":4,"clip":2}
        ]))
        .unwrap(),
    );
    let cell = |scene, clip| Cell {
        track: TRACK,
        scene: Some(SceneId(scene)),
        clip: ClipId(clip),
    };
    let (old, survivor) = (cell(3, 1), cell(4, 2));
    let mut shell = test_window(source, egui::Context::default(), "scenes");
    let handle = shell.workspace.handle.clone();
    let work = &mut shell.workspace;
    work.selection.cell(old, false);
    assert!(work.copy_selection(&handle.view()));
    work.selection.cells(vec![old, survivor], false);

    let unassign = |scene| {
        handle
            .submit(Transaction {
                cmds: vec![Command::SetSceneClip {
                    scene: SceneId(scene),
                    track: TRACK,
                    clip: None,
                }],
                label: "Unassign".into(),
                author: Author::Api,
                at: At::Now,
            })
            .recv()
            .unwrap()
            .unwrap();
        handle.view()
    };
    let view = unassign(3);
    assert!(view.session.project.clip(old.clip).is_some());
    assert!(!work.can_copy_selection(&view));
    work.selection.retain_live_cells(&view.session.project);
    assert_eq!(work.selection.focus, Selection::Clip(TRACK, survivor.clip));
    assert_eq!(
        work.selection.cursor,
        Some(Cursor::Scene(TRACK, SceneId(4)))
    );
    assert!(work.can_copy_selection(&view));
    assert!(work.copy_selection(&view));

    let dest = Session::default();
    let cmds = work
        .clipboard
        .payload
        .as_ref()
        .unwrap()
        .plan(&dest.project, &EditSelection::default())
        .unwrap();
    let pasted = apply(dest, cmds).project;
    assert_eq!(pasted.tracks[0].clips.len(), 1);
    assert_eq!(pasted.tracks[0].clips[0].name, "Survivor");
    let view = unassign(4);
    work.selection.retain_live_cells(&view.session.project);
    assert_eq!(work.selection, EditSelection::default());
    assert!(!work.can_copy_selection(&view));
}

#[test]
fn pasting_scene_rows_counts_bars_at_the_timeline_cursor() {
    use crate::{model::SceneId, ui::next::selection::Cell};
    use serde_json::json;

    let source = apply(
        Session::default(),
        serde_json::from_value(json!([
            {"cmd":"add_track","name":"Keys"}, {"cmd":"add_clip","track":0},
            {"cmd":"set_clip_length","clip":1,"len":480},
            {"cmd":"add_scene","name":"Intro"}, {"cmd":"add_scene","name":"Middle"},
            {"cmd":"add_scene","name":"End"},
            {"cmd":"set_scene_clip","track":0,"scene":2,"clip":1},
            {"cmd":"set_scene_clip","track":0,"scene":4,"clip":1}
        ]))
        .unwrap(),
    );
    let cell = |row| Cell {
        track: TRACK,
        scene: Some(SceneId(row)),
        clip: CLIP,
    };
    let copied = Payload::copy(&source.project, &Items::Clips(vec![cell(2), cell(4)])).unwrap();
    let dest = apply(
        source.clone(),
        serde_json::from_value(json!([
            {"cmd":"set_meter_change","bar":2,"num":7,"den":8},
            {"cmd":"set_meter_change","bar":3,"num":3,"den":4}
        ]))
        .unwrap(),
    );
    // The empty middle scene still takes one bar. Keep an off-beat insertion offset.
    for (session, tick, next) in [
        (&source, 3840, 11520),
        (&dest, 3840, 10080),
        (&dest, 4080, 10320),
    ] {
        let mut selection = EditSelection::default();
        selection.choose_insertion(&session.project, tick);
        let pasted = apply(
            session.clone(),
            copied.plan(&session.project, &selection).unwrap(),
        );
        let timeline = &pasted.project.tracks[0].timeline;
        assert_eq!([timeline[0].start, timeline[1].start], [tick, next]);
    }

    let mut selection = EditSelection::default();
    selection.choose_insertion(&dest.project, u32::MAX - 480);
    assert!(copied.plan(&dest.project, &selection).is_none());
}

#[test]
fn a_ruler_insertion_keeps_its_track_and_tick_when_scene_slots_change() {
    use crate::{model::SceneId, ui::next::selection::Cell};
    use serde_json::json;

    let source = apply(Session::default(), serde_json::from_value(json!([
        {"cmd":"add_track","name":"Bass"},{"cmd":"add_track","name":"Keys"},
        {"cmd":"add_clip","track":0,"name":"Pulse"},{"cmd":"add_clip","track":1,"name":"Arp"},
        {"cmd":"add_scene","name":"First"},{"cmd":"set_scene_clip","track":0,"scene":4,"clip":2},
        {"cmd":"set_scene_clip","track":1,"scene":4,"clip":3}
    ])).unwrap());
    let scene = SceneId(4);
    let cell = |track, clip| Cell {
        track: TrackId(track),
        clip: ClipId(clip),
        scene: Some(scene),
    };
    let bass = cell(0, 2);
    let keys = cell(1, 3);
    let mut selected = EditSelection::default();
    selected.cells(vec![bass, keys], false);
    let copied = Payload::copy(&source.project, &Items::Clips(vec![bass])).unwrap();
    let tick = 23_040;
    selected.choose_insertion(&source.project, tick);

    let unassign = |cell: Cell| Command::SetSceneClip {
        scene,
        track: cell.track,
        clip: None,
    };
    for (removed, remaining) in [(keys, bass), (bass, keys)] {
        let changed = apply(source.clone(), vec![unassign(removed)]);
        let mut current = selected.clone();
        current.retain_live_cells(&changed.project);
        assert_eq!(current.items, Items::Clips(vec![remaining]));
        assert_eq!(
            current.focus,
            Selection::Clip(remaining.track, remaining.clip)
        );
        let check = |s: &Session, selection: &EditSelection| {
            let pasted = apply(s.clone(), copied.plan(&s.project, selection).unwrap());
            assert_eq!(pasted.project.scenes, s.project.scenes);
            let placements = &pasted.project.track(bass.track).unwrap().timeline;
            assert_eq!(placements.len(), 1);
            assert_eq!(placements[0].start, tick);
            assert!(
                pasted
                    .project
                    .track(keys.track)
                    .unwrap()
                    .timeline
                    .is_empty()
            );
        };
        check(&changed, &current);

        let empty = apply(changed, vec![unassign(remaining)]);
        current.retain_live_cells(&empty.project);
        assert_eq!(current.items, Items::None);
        assert_eq!(current.focus, Selection::None);
        check(&empty, &current);

        let missing = apply(empty, vec![Command::RemoveTrack { track: bass.track }]);
        assert!(copied.plan(&missing.project, &current).is_none());
    }
}

fn draw_frame(ctx: &egui::Context, shell: &mut crate::ui::next::Shell, events: Vec<egui::Event>) {
    let _ = frame_controls(ctx, shell, events);
}

fn frame_controls(
    ctx: &egui::Context,
    shell: &mut crate::ui::next::Shell,
    events: Vec<egui::Event>,
) -> Option<egui::accesskit::TreeUpdate> {
    let mut frame = eframe::Frame::_new_kittest();
    let input = egui::RawInput {
        events,
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 960.0),
        )),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| eframe::App::ui(shell, ui, &mut frame));
    out.textures_delta.clear();
    out.platform_output.accesskit_update
}

#[test]
fn studio_copy_reconciles_placements_against_the_displayed_project() {
    use crate::ui::next::state::View as Tab;

    let session = source();
    let placements = session.project.tracks[0].timeline.to_vec();
    let ctx = egui::Context::default();
    let mut shell = test_window(session, ctx.clone(), "placements");
    let handle = shell.workspace.handle.clone();
    let remove = |p: Placement| {
        handle
            .submit(Transaction {
                cmds: vec![Command::RemovePlacement {
                    track: TRACK,
                    start: p.start,
                    expected: Some(p),
                }],
                author: Author::Api,
                at: At::Now,
                label: "Remove placement".into(),
            })
            .recv()
            .unwrap()
            .unwrap();
    };

    shell.window.view = Tab::Studio;
    shell
        .workspace
        .selection
        .notes(TRACK, CLIP, 0, BTreeSet::from([1]));
    assert!(shell.workspace.copy_selection(&handle.view()));
    shell
        .workspace
        .selection
        .placements(placements.iter().map(|&p| (TRACK, p)).collect(), false);
    remove(placements[1]);
    // A pending Timeline edit can keep the gesture selection until its receipt.
    let pending = shell.workspace.selection.clone();
    assert!(shell.workspace.can_copy_selection(&handle.view()));
    assert!(shell.workspace.copy_selection(&handle.view()));
    assert_eq!(shell.workspace.selection, pending);

    shell
        .workspace
        .selection
        .notes(TRACK, CLIP, 0, BTreeSet::from([1]));
    assert!(shell.workspace.copy_selection(&handle.view()));
    shell.workspace.selection = pending;
    draw_frame(&ctx, &mut shell, vec![egui::Event::Copy]);
    let Payload::Clips { entries, .. } = shell.workspace.clipboard.payload.as_deref().unwrap()
    else {
        panic!("Copy left the previous notes on the clipboard");
    };
    let [entry] = entries.as_ref() else {
        panic!("Copy must keep one placement");
    };
    let Location::Timeline { start, len, offset } = entry.location else {
        panic!("expected Timeline placement");
    };
    assert_eq!(
        (start, len, offset),
        (0, placements[0].len, placements[0].offset)
    );
    assert_eq!(
        shell.workspace.selection.items,
        Items::Placements(vec![(TRACK, placements[0])])
    );

    remove(placements[0]);
    draw_frame(&ctx, &mut shell, vec![]);
    assert_eq!(shell.workspace.selection.items, Items::None);
    assert!(!shell.workspace.can_copy_selection(&handle.view()));
}

#[test]
fn paste_availability_checks_every_occupied_destination_scene_slot() {
    use crate::{model::SceneId, ui::next::selection::Cell};
    use serde_json::json;

    let source = apply(
        Session::default(),
        serde_json::from_value(json!([
            {"cmd":"add_track","name":"Bass"}, {"cmd":"add_clip","track":0,"name":"First"},
            {"cmd":"add_clip","track":0,"name":"Second"},
            {"cmd":"add_scene","name":"Intro"}, {"cmd":"add_scene","name":"Verse"},
            {"cmd":"set_scene_clip","track":0,"scene":3,"clip":1},
            {"cmd":"set_scene_clip","track":0,"scene":4,"clip":2}
        ]))
        .unwrap(),
    );
    let mut shell = test_window(source, egui::Context::default(), "scene-paste");
    let work = &mut shell.workspace;
    let handle = work.handle.clone();
    work.selection.cells(
        vec![
            Cell {
                track: TRACK,
                scene: Some(SceneId(3)),
                clip: CLIP,
            },
            Cell {
                track: TRACK,
                scene: Some(SceneId(4)),
                clip: ClipId(2),
            },
        ],
        false,
    );
    assert!(work.copy_selection(&handle.view()));
    work.selection.scene_cursor(TRACK, SceneId(3));
    let shown = handle.view();
    assert!(work.can_paste_selection(&shown));
    let before_lock = work
        .clipboard
        .payload
        .as_ref()
        .unwrap()
        .plan(&shown.session.project, &work.selection)
        .unwrap();
    handle
        .submit(Transaction {
            cmds: vec![Command::Lock {
                target: LockTarget::Clip(ClipId(2)),
            }],
            author: Author::User,
            at: At::Now,
            label: "Lock second slot".into(),
        })
        .recv()
        .unwrap()
        .unwrap();
    assert!(!work.can_paste_selection(&handle.view()));
    assert!(!work.paste_selection(&handle.view()));
    assert!(
        submit_edit(
            &handle,
            shown.epoch(),
            &shown.session.project,
            before_lock,
            PASTE
        )
        .recv()
        .unwrap()
        .is_err()
    );
    work.selection.scene_cursor(TRACK, SceneId(4));
    assert!(!work.can_paste_selection(&handle.view()));
    work.selection.timeline_cursor(TRACK, 0);
    assert!(work.can_paste_selection(&handle.view()));
}

#[test]
fn studio_copy_keeps_surviving_notes_and_automation_points() {
    let session = source();
    let lane = &session.project.tracks[0].clips[0].automation[0];
    let (target, keep) = (lane.target, lane.points[1]);
    let ctx = egui::Context::default();
    let mut shell = test_window(session, ctx.clone(), "editor-items");
    shell.window.view = crate::ui::next::state::View::Studio;
    let handle = shell.workspace.handle.clone();
    handle
        .submit(Transaction {
            cmds: vec![
                Command::RemoveNotes {
                    clip: CLIP,
                    ids: vec![1],
                },
                Command::SetAutomation {
                    allow_tail: false,
                    clip: CLIP,
                    target,
                    points: vec![keep],
                },
            ],
            author: Author::Api,
            at: At::Now,
            label: "Remove a note and point".into(),
        })
        .recv()
        .unwrap()
        .unwrap();

    shell
        .workspace
        .selection
        .notes(TRACK, CLIP, 0, [1, 2].into());
    draw_frame(&ctx, &mut shell, vec![egui::Event::Copy]);
    let Some(Payload::Notes(notes)) = shell.workspace.clipboard.payload.as_deref() else {
        panic!("expected surviving note");
    };
    assert_eq!(notes.len(), 1);
    assert_eq!((notes[0].start, notes[0].pitch), (0, 57));
    assert_eq!(shell.workspace.selection.note_ids(CLIP), [2].into());

    shell
        .workspace
        .selection
        .points(TRACK, CLIP, target, 0, [120, keep.tick].into());
    draw_frame(&ctx, &mut shell, vec![egui::Event::Copy]);
    let Some(Payload::Points { points, .. }) = shell.workspace.clipboard.payload.as_deref() else {
        panic!("expected surviving point");
    };
    assert_eq!(points.as_slice(), [AutoPoint { tick: 0, ..keep }]);
    assert_eq!(
        shell.workspace.selection.point_ticks(CLIP, target),
        [keep.tick].into()
    );

    shell
        .workspace
        .selection
        .time(vec![TrackId(99), TRACK], 480, 1440);
    draw_frame(&ctx, &mut shell, vec![egui::Event::Copy]);
    assert!(
        matches!(&shell.workspace.selection.items, Items::Time {tracks, start:480, end:1440} if tracks==&[TRACK])
    );
    assert!(
        matches!(shell.workspace.clipboard.payload.as_deref(), Some(Payload::Clips { entries, .. })
        if entries.len() == 1 && matches!(entries[0].location, Location::Timeline { start: 0, len: 960, offset: 120 }))
    );
}

#[test]
fn a_delayed_timeline_track_add_respects_later_panel_choices() {
    use crate::ui::next::{Selection, state::View};
    use egui::{
        Event, Key, Modifiers,
        accesskit::{Action, ActionRequest, TreeId},
    };
    use std::time::Duration;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Choice {
        Add,
        Mixer,
        CloseDetail,
        Reselect,
        Replace,
    }
    for choice in [
        Choice::Add,
        Choice::Mixer,
        Choice::CloseDetail,
        Choice::Reselect,
        Choice::Replace,
    ] {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut shell = test_window(source(), ctx.clone(), "timeline-add-panel");
        shell.window.view = View::Timeline;
        shell.window.mixer = choice == Choice::Add;
        shell.window.detail = !shell.window.mixer;
        shell.workspace.selection.track(TRACK);
        let tree = frame_controls(&ctx, &mut shell, vec![]).unwrap();
        let click = |id: &str| {
            let (target_node, _) = tree
                .nodes
                .iter()
                .find(|(_, n)| n.author_id() == Some(id))
                .unwrap();
            Event::AccessKitActionRequest(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: *target_node,
                data: None,
            })
        };
        assert_eq!(shell.window.detail, choice != Choice::Add);
        let handle = shell.workspace.handle.clone();
        let before = handle.view().session.project.tracks.len();
        let wait = Duration::from_secs(5);
        let fence = || Transaction {
            cmds: vec![],
            at: At::Now,
            author: Author::Api,
            label: "Read order".into(),
        };
        let (release, blocked) = crossbeam_channel::bounded(1);
        let _hold =
            handle.submit_checked(handle.view().epoch(), fence(), "Read order", move |_| {
                blocked.recv_timeout(wait).unwrap();
                false
            });
        draw_frame(&ctx, &mut shell, vec![click("track.add")]);
        let complete =
            handle.submit_checked(handle.view().epoch(), fence(), "Read order", |_| false);
        match choice {
            Choice::Mixer => {
                draw_frame(&ctx, &mut shell, vec![click("view.scenes")]);
                assert_eq!(shell.window.view, View::Scenes);
                draw_frame(
                    &ctx,
                    &mut shell,
                    vec![Event::Key {
                        key: Key::M,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers {
                            ctrl: true,
                            command: true,
                            alt: true,
                            ..Default::default()
                        },
                    }],
                );
                assert!(shell.window.mixer && !shell.window.detail);
            }
            Choice::CloseDetail => {
                draw_frame(&ctx, &mut shell, vec![click("layout.panel.detail")]);
                assert!(!shell.window.detail);
            }
            Choice::Reselect => shell.workspace.selection.track(TRACK),
            Choice::Add | Choice::Replace => {}
        }
        release.send(()).unwrap();
        assert!(complete.recv_timeout(wait).unwrap().is_err());
        let view = handle.view();
        assert_eq!(view.session.project.tracks.len(), before + 1);
        let added = view.session.project.tracks.last().unwrap().id;
        assert_ne!(added, TRACK);
        if choice == Choice::Replace {
            assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
            handle.user(
                "Replacement",
                Command::AddTrack {
                    name: "Replacement".into(),
                    role: None,
                },
            );
            assert!(
                handle
                    .submit_checked(handle.view().epoch(), fence(), "Read order", |_| false)
                    .recv_timeout(wait)
                    .unwrap()
                    .is_err()
            );
            assert_eq!(
                handle.view().session.project.track(added).unwrap().name,
                "Replacement"
            );
        }
        draw_frame(&ctx, &mut shell, vec![]);
        draw_frame(&ctx, &mut shell, vec![]);
        assert_eq!(shell.window.mixer, choice == Choice::Mixer);
        assert_eq!(
            shell.window.detail,
            matches!(choice, Choice::Add | Choice::Replace | Choice::Reselect)
        );
        let expected = if choice == Choice::Add { added } else { TRACK };
        assert_eq!(shell.workspace.selection.focus, Selection::Track(expected));
    }
}

#[test]
fn paste_availability_checks_the_destination_parameter_of_points_and_clips() {
    use crate::{engine::params::Parameters, model::SceneId, ui::next::selection::Cell};
    use serde_json::json;

    let session = apply(Session::default(), serde_json::from_value(json!([
        {"cmd":"add_track", "name":"Keys"},
        {"cmd":"set_instrument", "track":0, "plugin":"clap:sine"},
        {"cmd":"add_clip", "track":0, "name":"Phrase"},
        {"cmd":"set_automation", "clip":1, "target":{"id":7}, "points":[{"tick":120,"value":0.25}]},
        {"cmd":"add_scene", "name":"Source"}, {"cmd":"add_scene", "name":"Empty"},
        {"cmd":"set_scene_clip", "track":0, "scene":2, "clip":1}
    ])).unwrap());
    let mut workspace =
        test_window(session, egui::Context::default(), "paste-parameters").workspace;
    let handle = workspace.handle.clone();
    let controls = [7, 19].map(|id| km_ipc::wire::ParamInfo {
        id,
        name: format!("Parameter {id}"),
        max: 1.0,
        automatable: true,
        ..Default::default()
    });
    handle.shared().publish_controls(
        [(
            TRACK,
            Parameters::new("clap:sine".into(), controls.into()).into(),
        )]
        .into_iter(),
    );
    let points = |id| {
        let mut s = EditSelection::default();
        s.points(
            TRACK,
            CLIP,
            ParamTarget { insert: None, id },
            960,
            [120].into(),
        );
        s
    };
    let mut cell = EditSelection::default();
    cell.cell(
        Cell {
            track: TRACK,
            clip: CLIP,
            scene: Some(SceneId(2)),
        },
        false,
    );
    let mut empty = EditSelection::default();
    empty.scene_cursor(TRACK, SceneId(3));
    for locked in [None, Some(19), Some(7)] {
        if let Some(id) = locked {
            // A receipt puts both the planner and menu on the same committed view.
            handle
                .submit(Transaction {
                    at: At::Now,
                    author: Author::User,
                    label: "Lock parameter".into(),
                    cmds: vec![Command::Lock {
                        target: LockTarget::Param { track: TRACK, id },
                    }],
                })
                .recv()
                .unwrap()
                .unwrap();
        }
        let view = handle.view();
        for (copied, destination, enabled) in [
            (points(7), points(7), locked != Some(7)),
            (points(7), points(19), locked.is_none()),
            (cell.clone(), empty.clone(), locked != Some(7)),
        ] {
            workspace.selection = copied;
            assert!(workspace.copy_selection(&view));
            workspace.selection = destination;
            let payload = workspace.clipboard.payload.as_ref().unwrap();
            assert_eq!(
                payload
                    .plan(&view.session.project, &workspace.selection)
                    .is_some(),
                enabled
            );
            assert_eq!(workspace.can_paste_selection(&view), enabled);
        }
    }
}

mod duplicate;
mod expression;
