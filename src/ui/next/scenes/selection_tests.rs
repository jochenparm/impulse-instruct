//! Exercise the real grid and arrangement hit areas with physical pointer events.
use super::super::{Shell, selection::Items, timeline};
use super::*;
use crate::{
    agent,
    api::EngineApi,
    command::{Session, apply_tx},
    conductor,
};
use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, accesskit::TreeUpdate};
use serde_json::json;

fn rect(tree: &TreeUpdate, id: &str) -> Rect {
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(id))
        .unwrap_or_else(|| panic!("missing {id}"));
    let r = node.bounds().unwrap();
    Rect::from_min_max(
        pos2(r.x0 as f32, r.y0 as f32),
        pos2(r.x1 as f32, r.y1 as f32),
    )
}

#[test]
fn grid_cells_and_arrangement_ranges_follow_pointer_hits_in_both_directions() {
    let tx = Transaction {
        label: "Fixture".into(),
        author: Author::User,
        at: At::Now,
        cmds: serde_json::from_value(json!([
            {"cmd":"add_track","name":"Bass"},{"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse"},{"cmd":"add_clip","track":1,"name":"Arp"},
            {"cmd":"add_scene","name":"First"},{"cmd":"add_scene","name":"Second"},
            {"cmd":"set_scene_clip","scene":4,"track":0,"clip":2},
            {"cmd":"set_scene_clip","scene":4,"track":1,"clip":3},
            {"cmd":"set_scene_clip","scene":5,"track":0,"clip":2},
            {"cmd":"place_clip","clip":2,"start":3840,"len":3840},
            {"cmd":"place_clip","clip":3,"start":7680,"len":7680}
        ]))
        .unwrap(),
    };
    let session = apply_tx(Session::default(), &tx, 0).unwrap().session;
    let (handle, _clock, _) = conductor::spawn(session, Box::new(|_| true));
    let frame_view = handle.view();
    let engine = EngineApi {
        data_dir: std::env::temp_dir().join(format!("km-selection-{}", std::process::id())),
        ..Default::default()
    };
    let agent = agent::spawn_with(
        handle.clone(),
        engine.registry.clone(),
        agent::scripted_models(vec![], vec![]),
        agent::outside::Outside::new(None, engine.data_dir.clone()).without_provider(),
    );
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut shell = Shell::new(ctx.clone(), None, handle.clone(), engine, agent);
    let initial_history = frame_view.history_cursor;
    let draw =
        |shell: &mut Shell, arrangement: bool, mut events: Vec<Event>, modifiers: Modifiers| {
            events.insert(0, Event::ModifiersChanged(modifiers));
            let input = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 800.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                if arrangement {
                    timeline::show(
                        ui,
                        &mut shell.window,
                        &mut shell.workspace,
                        &frame_view,
                        handle.clock().1,
                    )
                } else {
                    show(ui, &mut shell.window, &mut shell.workspace, &frame_view)
                }
            });
            out.textures_delta.clear();
            out.platform_output.accesskit_update.unwrap()
        };
    let gesture = |shell: &mut Shell, arrangement: bool, from: Pos2, to: Pos2, shift: bool| {
        let modifiers = Modifiers {
            shift,
            ..Modifiers::NONE
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers,
        };
        draw(
            shell,
            arrangement,
            vec![Event::PointerMoved(from), button(from, true)],
            modifiers,
        );
        if from != to {
            draw(shell, arrangement, vec![Event::PointerMoved(to)], modifiers);
        }
        draw(shell, arrangement, vec![button(to, false)], modifiers);
    };
    let tree = draw(&mut shell, false, vec![], Modifiers::NONE);
    let first = rect(&tree, "scenes.cell.4.0.select").center();
    let keys = rect(&tree, "scenes.cell.4.1.select").center();
    let empty = rect(&tree, "scenes.cell.5.1.select").center();
    let cell = |track, scene, clip| Cell {
        track: TrackId(track),
        scene: Some(SceneId(scene)),
        clip: ClipId(clip),
    };
    let pulse = cell(0, 4, 2);
    let arp = cell(1, 4, 3);
    let other_pulse = cell(0, 5, 2);
    gesture(&mut shell, false, first, first, false);
    gesture(&mut shell, false, keys, keys, true);
    assert_eq!(
        shell.workspace.selection.items,
        Items::Clips(vec![pulse, arp])
    );
    assert!(
        !shell.workspace.selection.has_cell(other_pulse),
        "same clip in another scene"
    );
    gesture(&mut shell, false, first, first, true);
    assert_eq!(shell.workspace.selection.items, Items::Clips(vec![arp]));
    gesture(&mut shell, false, empty, first, false);
    assert_eq!(
        shell.workspace.selection.items,
        Items::Clips(vec![pulse, arp, other_pulse])
    );

    let tree = draw(&mut shell, true, vec![], Modifiers::NONE);
    let top = rect(&tree, "timeline.track.0.lane");
    let bottom = rect(&tree, "timeline.track.1.lane");
    let bass = rect(&tree, "timeline.placement.0.3840").center();
    let keys = rect(&tree, "timeline.placement.1.7680").center();
    let placed = frame_view.session.project.tracks[0].timeline[0];
    let other = frame_view.session.project.tracks[1].timeline[0];
    gesture(&mut shell, true, bass, bass, false);
    gesture(&mut shell, true, keys, keys, true);
    assert_eq!(
        shell.workspace.selection.items,
        Items::Placements(vec![(TrackId(0), placed), (TrackId(1), other)])
    );
    gesture(&mut shell, true, bass, bass, true);
    assert_eq!(
        shell.workspace.selection.items,
        Items::Placements(vec![(TrackId(1), other)])
    );

    assert_eq!(
        shell.workspace.timeline.placement_fields(),
        (other.start, other.len)
    );

    // Empty space after the blocks, back to their start across both tracks.
    let x = |p: f32| top.left() + p * top.width();
    let from = pos2(x(5.0 / 8.0), bottom.center().y);
    let to = pos2(x(1.0 / 8.0), top.center().y);
    gesture(&mut shell, true, from, to, false);
    assert_eq!(
        shell.workspace.selection.items,
        Items::Time {
            tracks: vec![TrackId(0), TrackId(1)],
            start: 3840,
            end: 19200
        }
    );
    gesture(&mut shell, true, from, to, true);
    assert_eq!(
        shell.workspace.selection.items,
        Items::Placements(vec![(TrackId(0), placed), (TrackId(1), other)])
    );
    assert_eq!(handle.view().history_cursor, initial_history);
}

#[test]
fn a_new_slot_follows_its_own_clip_unless_the_user_moved_on() {
    use crate::ui::next::screen_tests::{Screen, press, release, test_window};
    use std::time::Duration;

    enum Later {
        Unrelated,
        NewSelection,
        Recreated,
    }
    let wait = Duration::from_secs(2);
    for later in [Later::Unrelated, Later::NewSelection, Later::Recreated] {
        let session = apply_tx(
            Session::default(),
            &Transaction {
                label: "Set up".into(),
                author: Author::Api,
                at: At::Now,
                cmds: serde_json::from_value(json!([
                    {"cmd":"add_track","name":"Bass"},
                    {"cmd":"add_scene","name":"Intro"},
                    {"cmd":"add_track","name":"Keys"}
                ]))
                .unwrap(),
            },
            0,
        )
        .unwrap()
        .session;
        let mut shell = test_window(session, egui::Context::default(), "new-scene-clip");
        let h = shell.workspace.handle.clone();
        let screen = Screen::new(vec2(1200., 800.));
        let paint = |shell: &mut Shell, events| {
            let v = h.view();
            screen.frame(events, |ui| {
                show(ui, &mut shell.window, &mut shell.workspace, &v)
            })
        };
        paint(&mut shell, vec![]);
        let at = paint(&mut shell, vec![])["scenes.cell.1.0.select"]
            .rect
            .center();
        for _ in 0..2 {
            paint(&mut shell, press(at));
            paint(&mut shell, release(at));
        }
        // Drain the edit without letting the next frame see the reply yet.
        assert!(
            h.undo_when_at(Some(u64::MAX))
                .recv_timeout(wait)
                .unwrap()
                .is_none()
        );
        let created = h.view();
        assert_eq!(created.session.project.tracks[0].clips.len(), 1);
        let id = created.session.project.tracks[0].clips[0].id;
        match later {
            Later::NewSelection => shell.workspace.selection.track(TrackId(2)),
            Later::Unrelated => {
                h.submit(Transaction {
                    label: "Add track".into(),
                    author: Author::Api,
                    at: At::Now,
                    cmds: vec![Command::AddTrack {
                        name: "Brass".into(),
                        role: None,
                    }],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
            }
            Later::Recreated => {
                assert!(h.undo().recv_timeout(wait).unwrap().is_some());
                let v = h.view();
                create::submit(
                    &h,
                    v.epoch(),
                    &v.session.project,
                    TrackId(0),
                    create::Destination::Slot(SceneId(1)),
                )
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
                assert_eq!(h.view().session.project.tracks[0].clips[0].id, id);
            }
        }
        let choice = shell.workspace.selection.clone();
        paint(&mut shell, vec![]);
        if matches!(later, Later::Unrelated) {
            assert_eq!(
                shell.workspace.selection.focus,
                Selection::Clip(TrackId(0), id)
            );
        } else {
            assert_eq!(shell.workspace.selection, choice);
        }
    }
}
