use super::*;
use egui::PointerButton::{Primary, Secondary};
use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput};

#[derive(Clone, Copy, PartialEq)]
enum Handoff {
    Separate,
    AllQueued,
    AllQueuedReconnected,
    QueuedClick,
    SeparateClick,
    TailMove,
    SeparateTail,
    OtherButtonTapped,
    Grouped,
    SecondaryClick,
    ThirdPress,
    Reconnected,
}

#[test]
fn each_send_keeps_its_release_value_and_undo_step() {
    for second_button in [Primary, Secondary] {
        let separate = edit_both_sends(Handoff::Separate, Primary, second_button);
        assert!(separate[0] > 1.5 && separate[1] < 0.5);
        assert_eq!(
            edit_both_sends(Handoff::Grouped, Primary, second_button),
            separate
        );
    }
    let clicked = edit_both_sends(Handoff::SecondaryClick, Primary, Secondary);
    assert!(clicked[0] > 1.5 && clicked[1] < 0.9);
}

#[test]
fn tapping_another_button_keeps_the_held_send_moving() {
    for owner in [PointerButton::Primary, PointerButton::Secondary] {
        assert_eq!(
            edit_both_sends(Handoff::OtherButtonTapped, Primary, owner),
            edit_both_sends(Handoff::Separate, Primary, owner)
        );
    }
}

#[test]
fn three_quick_slider_gestures_keep_their_undo_order() {
    let levels = edit_both_sends(Handoff::ThirdPress, Primary, Secondary);
    assert!(levels[0] < 0.6 && levels[1] < 0.9);
}

#[test]
fn the_next_press_cannot_target_a_reconnected_send() {
    for handoff in [Handoff::Reconnected, Handoff::AllQueuedReconnected] {
        let levels = edit_both_sends(handoff, Primary, Primary);
        assert!(levels[0] > 1.5);
        assert_eq!(levels[1], 0.79);
    }
}

fn edit_both_sends(
    handoff: Handoff,
    first_button: PointerButton,
    second_button: PointerButton,
) -> [f32; 2] {
    use crate::model::BusId;

    let (handle, _ports, _thread) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    let wait = std::time::Duration::from_secs(2);
    let submit = |cmds| {
        handle
            .submit(Transaction {
                author: Author::Api,
                at: At::Now,
                label: "Set up sends".into(),
                cmds,
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
    };
    let track = TrackId(0);
    submit(vec![
        Command::AddTrack {
            name: "Bass".into(),
            role: None,
        },
        Command::AddBus {
            name: "Room".into(),
        },
        Command::AddBus {
            name: "Echo".into(),
        },
        Command::SetSend {
            track,
            bus: BusId(1),
            level: Some(1.0),
        },
        Command::SetSend {
            track,
            bus: BusId(2),
            level: Some(1.0),
        },
    ]);
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut mixer = MixerRouting::default();
    let mut frame = |events| {
        let mut output = ctx.run_ui(
            RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                let view = handle.view();
                let project = &view.session.project;
                let seen = Seen {
                    view: &view,
                    keys: vec![],
                    plugins: &[],
                    status: &[],
                    supervisor: None,
                    handle: &handle,
                };
                mixer.sends(ui, project, &project.tracks[0], &seen);
                mixer.finish_drag(ui, &handle);
            },
        );
        output.textures_delta.clear();
        output
    };
    let painted = frame(Vec::new()).platform_output.accesskit_update.unwrap();
    let point = |bus: u64, fraction| {
        let id = format!("mixer.track.0.send.{bus}.level");
        let bounds = painted
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(id.as_str()))
            .unwrap()
            .1
            .bounds()
            .unwrap();
        Pos2::new(
            (bounds.x0 + (bounds.x1 - bounds.x0) * fraction) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        )
    };
    let button = |pos, button, pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let a = point(
        1,
        if matches!(handoff, Handoff::QueuedClick | Handoff::SeparateClick) {
            0.85
        } else {
            0.57
        },
    );
    let a_release = point(1, 0.85);
    let b = point(2, 0.40);
    let b_release = point(2, 0.18);
    let first = vec![Event::PointerMoved(a), button(a, first_button, true)];
    let batch = matches!(
        handoff,
        Handoff::AllQueued | Handoff::AllQueuedReconnected | Handoff::QueuedClick
    );
    if !batch {
        let _ = frame(first.clone());
    }
    // The last motion on A is delivered with the release, never previewed in an earlier frame.
    let mut release = vec![
        Event::PointerMoved(a_release),
        button(a_release, first_button, false),
    ];
    if matches!(
        handoff,
        Handoff::Reconnected | Handoff::AllQueuedReconnected
    ) {
        let reconnect = |level| Command::SetSend {
            track,
            bus: BusId(2),
            level,
        };
        submit(vec![reconnect(None), reconnect(Some(0.79))]);
    }
    if batch {
        release.splice(0..0, first);
    }
    let mut press = vec![Event::PointerMoved(b), button(b, second_button, true)];
    if matches!(handoff, Handoff::SecondaryClick | Handoff::ThirdPress) {
        // The entire second click is already in the same native batch.
        press.push(button(b, second_button, false));
    }
    if handoff == Handoff::ThirdPress {
        let a_again = point(1, 0.23);
        press.extend([
            Event::PointerMoved(a_again),
            button(a_again, Primary, true),
            button(a_again, Primary, false),
        ]);
    }
    if matches!(handoff, Handoff::TailMove | Handoff::SeparateTail) {
        let motion = Event::PointerMoved(point(1, 0.12));
        if handoff == Handoff::TailMove {
            release.push(motion);
            let _ = frame(release);
        } else {
            let _ = frame(release);
            let _ = frame(vec![motion]);
        }
        let _ = frame(press);
    } else if matches!(
        handoff,
        Handoff::Separate | Handoff::SeparateClick | Handoff::OtherButtonTapped
    ) {
        let _ = frame(release);
        let _ = frame(press);
    } else {
        release.extend(press);
        let _ = frame(release);
    }
    if matches!(handoff, Handoff::SecondaryClick | Handoff::ThirdPress) {
        // eframe delivers any further requested paints after egui's per-frame pass limit.
        for _ in 0..3 {
            if ctx.has_requested_repaint() {
                let _ = frame(vec![]);
            }
        }
    } else {
        if handoff == Handoff::OtherButtonTapped {
            let other = if second_button == Primary {
                PointerButton::Secondary
            } else {
                Primary
            };
            let mid = point(2, 0.67);
            let _ = frame(vec![Event::PointerMoved(mid)]);
            let _ = frame(vec![button(mid, other, true)]);
            let _ = frame(vec![button(mid, other, false)]);
            submit(vec![]);
            assert_eq!(
                handle.view().session.project.tracks[0].sends[1].level,
                1.0,
                "the other button's release cannot commit the held send"
            );
        }
        let _ = frame(vec![Event::PointerMoved(b_release)]);
        let _ = frame(vec![button(b_release, second_button, false)]);
    }
    submit(vec![]); // Wait behind both releases in the conductor queue.
    let levels = || {
        let view = handle.view();
        let sends = &view.session.project.tracks[0].sends;
        [sends[0].level, sends[1].level]
    };
    let final_levels = levels();
    let mut first_release = final_levels[0];
    if handoff == Handoff::ThirdPress {
        assert_eq!(
            handle.undo().recv_timeout(wait).unwrap().as_deref(),
            Some("Set send")
        );
        let [a, b] = levels();
        assert!(a > 1.5);
        assert_eq!(b, final_levels[1]);
        first_release = a;
    }
    if matches!(
        handoff,
        Handoff::Reconnected | Handoff::AllQueuedReconnected
    ) {
        assert_eq!(
            handle.undo().recv_timeout(wait).unwrap().as_deref(),
            Some("Set send")
        );
        assert_eq!(levels(), [1.0, 0.79]);
        return final_levels;
    }
    for expected in [[first_release, 1.0], [1.0, 1.0]] {
        assert_eq!(
            handle.undo().recv_timeout(wait).unwrap().as_deref(),
            Some("Set send")
        );
        assert_eq!(levels(), expected);
    }
    final_levels
}

#[test]
fn complete_gestures_in_one_batch_match_separate_inputs() {
    for first in [Primary, Secondary] {
        for second in [Primary, Secondary] {
            let separate = edit_both_sends(Handoff::Separate, first, second);
            assert!(separate[0] > 1.5 && separate[1] < 0.5);
            assert_eq!(edit_both_sends(Handoff::AllQueued, first, second), separate);
        }
        let click = edit_both_sends(Handoff::SeparateClick, first, Primary);
        assert_eq!(edit_both_sends(Handoff::QueuedClick, first, Primary), click);
    }
}

#[test]
fn unpressed_motion_cannot_change_a_released_send() {
    for first in [Primary, Secondary] {
        let separate = edit_both_sends(Handoff::SeparateTail, first, Primary);
        assert!(separate[0] > 1.5);
        assert_eq!(edit_both_sends(Handoff::TailMove, first, Primary), separate);
    }
}
