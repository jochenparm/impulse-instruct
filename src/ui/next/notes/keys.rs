use super::*;
use crate::{
    command::{Session, apply_tx},
    model::ClipId,
    ui::next::{
        Shell,
        screen_tests::{Screen, test_window},
    },
};
use egui::{Event, Modifiers};
use serde_json::json;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);
const MOVE: (Key, Modifiers) = (Key::ArrowRight, Modifiers::NONE);
const LONGER: (Key, Modifiers) = (Key::ArrowRight, Modifiers::SHIFT);
const SELECT: (Key, Modifiers) = (Key::A, Modifiers::COMMAND);

fn barrier(h: &Handle) {
    // A guarded Undo for an impossible step is a barrier, with no edit.
    assert!(
        h.undo_when_at(Some(u64::MAX))
            .recv_timeout(WAIT)
            .unwrap()
            .is_none()
    );
}

#[test]
fn each_adjustment_uses_the_grid_at_its_own_keypress() {
    let mut shell = phrase();
    send(
        &mut shell,
        &[
            SELECT,
            (Key::Num1, Modifiers::COMMAND),
            MOVE,
            (Key::Num2, Modifiers::COMMAND),
            LONGER,
            (Key::Num4, Modifiers::COMMAND),
            (Key::ArrowLeft, Modifiers::NONE),
        ],
    );
    assert_eq!(settled(&mut shell), [(359, 360), (1079, 720)]);
    assert!(shell.notes.error.is_none());
}

#[test]
fn a_press_on_the_first_result_cannot_discard_the_pending_second_key() {
    let mut shell = phrase();
    send(&mut shell, &[SELECT, MOVE, LONGER]);
    barrier(&shell.workspace.handle);
    // Input for the next frame arrives before the previous reply is collected.
    send(&mut shell, &[MOVE]);
    assert_eq!(settled(&mut shell), [(720, 360), (1440, 720)]);
    assert!(shell.notes.error.is_none());
}

#[test]
fn earlier_keys_stop_at_changed_notes_but_follow_their_own_result_across_other_edits() {
    for changed in [true, false] {
        let mut shell = phrase();
        send(&mut shell, &[SELECT, MOVE, LONGER]);
        let cmds = if changed {
            json!([{"cmd":"edit_notes","clip":1,"ids":[1],"len":180}])
        } else {
            json!([{"cmd":"set_tempo","bpm":135}])
        };
        shell
            .workspace
            .handle
            .submit(Transaction {
                at: At::Now,
                author: Author::User,
                label: "Other".into(),
                cmds: serde_json::from_value(cmds).unwrap(),
            })
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        if changed {
            assert_eq!(settled(&mut shell), [(480, 180), (1200, 480)]);
            assert!(
                shell
                    .notes
                    .error
                    .as_deref()
                    .is_some_and(|s| s.contains("selected notes changed"))
            );
        } else {
            assert_eq!(settled(&mut shell), [(480, 360), (1200, 720)]);
            assert!(shell.notes.error.is_none());
        }
    }
}

#[test]
fn a_clamped_key_cannot_swallow_the_next_step_or_move_the_new_selection() {
    let mut shell = phrase();
    let earlier = (Key::ArrowLeft, Modifiers::NONE);
    send(&mut shell, &[SELECT, earlier, earlier, LONGER]);
    shell.workspace.selection.track(TrackId(0));
    assert_eq!(settled(&mut shell), [(0, 360), (720, 720)]);
    assert_eq!(
        shell.workspace.selection.focus,
        Selection::Track(TrackId(0))
    );
}

fn phrase() -> Shell {
    let source = apply_tx(
        Session::default(),
        &Transaction {
            at: At::Now,
            author: Author::User,
            label: "Phrase".into(),
            cmds: serde_json::from_value(json!([
                {"cmd":"add_track","name":"Keys"},
                {"cmd":"add_clip","track":0,"bars":1,"notes":[
                    {"start":240,"len":120,"pitch":60},
                    {"start":960,"len":480,"pitch":65}
                ]}
            ]))
            .unwrap(),
        },
        0,
    )
    .unwrap()
    .session;
    let mut shell = test_window(source, Context::default(), "note-keys");
    shell.window.detail = true;
    shell
        .workspace
        .selection
        .notes(TrackId(0), ClipId(1), 0, Default::default());
    shell
}

fn send(shell: &mut Shell, keys: &[(Key, Modifiers)]) {
    let view = shell.workspace.handle.view();
    let events = keys
        .iter()
        .flat_map(|&(key, modifiers)| {
            [true, false].map(move |pressed| Event::Key {
                key,
                modifiers,
                pressed,
                physical_key: None,
                repeat: false,
            })
        })
        .collect();
    Screen::new(egui::vec2(1440., 880.)).frame(events, |ui| {
        egui::Panel::top("window.menu").show(ui, |ui| shell.menus(ui, &view, None));
    });
}

fn settled(shell: &mut Shell) -> Vec<(u32, u32)> {
    let h = shell.workspace.handle.clone();
    let screen = Screen::new(egui::vec2(1440., 880.));
    for _ in 0..8 {
        barrier(&h);
        let view = h.view();
        screen.frame(vec![], |ui| {
            shell.notes.show(ui.ctx(), &mut shell.workspace, &view)
        });
        if shell.notes.pending.is_none() {
            return view.session.project.tracks[0].clips[0]
                .notes
                .iter()
                .map(|n| (n.start, n.len))
                .collect();
        }
    }
    panic!("Note edits did not settle");
}

#[test]
fn each_note_key_in_a_single_frame_gets_its_own_undo() {
    let mut shell = phrase();
    send(&mut shell, &[SELECT, MOVE, LONGER]);
    assert_eq!(settled(&mut shell), [(480, 360), (1200, 720)]);
    assert!(shell.notes.error.is_none());
    assert!(
        shell
            .workspace
            .handle
            .undo()
            .recv_timeout(WAIT)
            .unwrap()
            .is_some()
    );
    assert_eq!(settled(&mut shell), [(480, 120), (1200, 480)]);
    assert!(
        shell
            .workspace
            .handle
            .undo()
            .recv_timeout(WAIT)
            .unwrap()
            .is_some()
    );
    assert_eq!(settled(&mut shell), [(240, 120), (960, 480)]);
}
