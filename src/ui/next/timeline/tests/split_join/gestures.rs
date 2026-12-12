use super::*;
use crate::ui::next::{
    Shell,
    screen_tests::{Screen, press, release, test_window},
    state::View as Page,
};

fn place(h: &Handle) {
    external_edit(
        h,
        json!([
            {"cmd":"add_clip","track":0,"name":"Loop"},
            {"cmd":"place_clip","clip":1,"start":0,"len":1920},
            {"cmd":"place_clip","clip":1,"start":3840,"len":1920}
        ]),
    );
}

fn select(h: &Handle, action: Action) -> EditSelection {
    external_edit(h, json!([{"cmd":"add_track","name":"One"}]));
    place(h);
    let view = h.view();
    let track = &view.session.project.tracks[0];
    let mut selection = EditSelection::default();
    selection.placement(track.id, track.timeline[0], false);
    if action == Action::Join {
        selection.placement(track.id, track.timeline[1], true);
    }
    selection.choose_insertion(&view.session.project, 960);
    selection
}

#[test]
fn edit_menu_does_not_transfer_a_held_action_to_a_replacement_clip() {
    for action in [Action::Split, Action::Join, Action::Duplicate] {
        let screen = Screen::new(egui::vec2(1440., 880.));
        let mut shell = test_window(Session::default(), egui::Context::default(), "held-edit");
        let h = shell.workspace.handle.clone();
        shell.window.view = Page::Timeline;
        shell.workspace.selection = select(&h, action);
        let frame = |shell: &mut Shell, events| {
            let view = h.view();
            screen.frame(events, |ui| {
                egui::Panel::top("window.menu").show(ui, |ui| shell.menus(ui, &view, None));
            })
        };
        let open = |shell: &mut Shell| {
            frame(shell, vec![]);
            let edit = frame(shell, vec![])["menu.edit"].rect.center();
            frame(shell, press(edit));
            frame(shell, release(edit));
            frame(shell, vec![]);
            let id = format!("menu.{}", action.entry().id);
            frame(shell, vec![])[&id].rect.center()
        };
        let point = open(&mut shell);
        frame(&mut shell, press(point));
        assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
        place(&h);
        let replaced = h.view();
        frame(&mut shell, vec![]);
        frame(&mut shell, release(point));
        assert_eq!(settled(&h).session, replaced.session);

        let point = open(&mut shell);
        frame(&mut shell, press(point));
        frame(&mut shell, release(point));
        assert_eq!(settled(&h).history_cursor, replaced.history_cursor + 1);
    }
}

#[test]
fn delayed_result_follows_only_the_placements_from_the_committed_edit() {
    enum Later {
        AddTrack,
        Rename,
        Replace,
    }
    for action in [Action::Split, Action::Join] {
        for later in [Later::AddTrack, Later::Rename, Later::Replace] {
            let (h, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
            let mut selection = select(&h, action);
            let mut timeline = Timeline::default();
            let before = h.view();
            let plan = timeline
                .plan(action, &before.session.project, &selection, 0)
                .unwrap();
            timeline.arrange(&h, before.epoch(), &selection, plan);
            let committed = settled(&h);
            let mut window = WindowState::default();
            timeline.refresh_selection(&before, 0., &mut selection, &mut window);
            if matches!(later, Later::Replace) {
                // Undo the operation and its input, then make identical placements with reused IDs.
                for _ in 0..2 {
                    assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
                }
                place(&h);
                let mut other = Timeline::default();
                let plan = other
                    .plan(action, &h.view().session.project, &selection, 0)
                    .unwrap();
                other.arrange(&h, before.epoch(), &selection, plan);
            } else if matches!(later, Later::Rename) {
                let clip = committed.session.project.tracks[0].timeline[0].clip;
                external_edit(
                    &h,
                    json!([{"cmd":"rename_clip","clip":clip,"name":"Verse"}]),
                );
            } else {
                external_edit(&h, json!([{"cmd":"add_track","name":"Unrelated"}]));
            }
            let view = settled(&h);
            let track = &view.session.project.tracks[0];
            assert_eq!(track.timeline, committed.session.project.tracks[0].timeline);
            timeline.refresh_selection(&view, 0., &mut selection, &mut window);
            let n = if action == Action::Join { 1 } else { 2 };
            let wanted =
                Items::Placements(track.timeline[..n].iter().map(|&p| (track.id, p)).collect());
            if matches!(later, Later::Replace) {
                assert_ne!(selection.items, wanted);
            } else {
                assert_eq!(selection.items, wanted);
            }
        }
    }
}
