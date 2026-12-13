use super::*;
use crate::engine::mix::Cycle;
use crate::tests::engine_tests::p19::sine_editor_button;
use km_ipc::shm::Transport;

#[test]
fn undo_first_native_gesture_after_loading_state() {
    check_replacement_undo(0.375, |slot| {
        let state = [0.375f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
        slot.request(Request::SetState, &state).unwrap();
    });
}

#[test]
fn undo_first_native_gesture_after_loading_preset() {
    check_replacement_undo(0.25, |slot| {
        let (Reply::Presets { presets }, _) = slot.request(Request::Presets, &[]).unwrap() else {
            panic!("expected presets");
        };
        let quiet = presets.into_iter().find(|p| p.name == "Quiet").unwrap();
        slot.request(Request::LoadPreset { id: quiet.id }, &[])
            .unwrap();
    });
}

fn live_gain(slot: &mut Slot) -> f64 {
    let (_, state) = slot.request(Request::GetState, &[]).unwrap();
    f64::from_le_bytes(state[..8].try_into().unwrap())
}

fn check_replacement_undo(loaded: f64, replace: fn(&mut Slot)) {
    check_gesture(loaded, replace, false);
    if std::env::var("KM_XVFB").as_deref() == Ok("1") {
        check_gesture(loaded, replace, true);
    }
}

fn check_gesture(loaded: f64, replace: fn(&mut Slot), editor: bool) {
    let Some(mut slot) = sine_slot() else {
        assert!(!editor, "build km-host for the native editor test");
        return;
    };
    let (chain, fd) = Chain::create().unwrap();
    slot.helper()
        .unwrap()
        .activate(48_000, 128, 0, None, fd.as_fd())
        .unwrap();
    slot.refresh_parameters();
    assert_eq!(live_gain(&mut slot), 0.5);

    let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
    let track = add_test_instrument(&handle, &slot);
    let wait = Duration::from_secs(5);
    handle.set_closing(false).recv_timeout(wait).unwrap();
    let view = handle.view();
    let key = SlotKey::Instrument { track };
    assert!(key.overrides(&view.session.project).unwrap().is_empty());
    slot.start_cursor(&view).unwrap();
    let title = format!("Replacement gain {}", slot.helper().unwrap().pid());
    if editor {
        slot.open_editor(title.clone(), false).unwrap();
    }
    replace(&mut slot);
    assert_eq!(live_gain(&mut slot), loaded);

    // The editor completes a gesture before GetParams can sample the replacement.
    if editor {
        sine_editor_button(&title, 192, true);
        sine_editor_button(&title, 192, false);
        let deadline = Instant::now() + wait;
        while !slot.helper().unwrap().notices.iter().any(|n| {
            matches!(
                n,
                Notice::ParamEdit {
                    id: 1,
                    edit: Edit::End,
                    at_ns: Some(_)
                }
            )
        }) {
            slot.request(Request::FlushEditorEdits, &[]).unwrap();
            assert!(Instant::now() < deadline, "missing native gain release");
        }
    } else {
        // Match a real editor: the plugin already holds the new value when the
        // supervisor sees Begin, Value and End together on the next rescan.
        slot.request(
            Request::ApplyEditorParameters {
                values: vec![(1, 0.75)],
            },
            &[],
        )
        .unwrap();
        let notices = &mut slot.helper().unwrap().notices;
        for edit in [Edit::Begin, Edit::Value(0.75), Edit::End] {
            notices.push_back(Notice::ParamEdit {
                id: 1,
                edit,
                at_ns: Some(view.cursor_started_ns),
            });
        }
    }
    assert_eq!(live_gain(&mut slot), 0.75);
    slot.refresh_parameters();
    assert_eq!(slot.parameters.current(1), Some(0.75));
    handle
        .shared()
        .publish_controls(std::iter::once((track, slot.parameters.clone())));
    slot.apply_notices(key, &handle, &view, Instant::now());

    let mut plan = ChainPlan {
        hold: None,
        chain: Arc::new(chain),
        stages: vec![Stage {
            before: 0,
            controls: Default::default(),
            key: None,
            helper_instance: slot.helper_instance,
            slot: 0,
            insert: None,
            parameters: slot.parameters.clone(),
        }],
        status: Default::default(),
    };
    let mut check_cursor = |action: Receiver<Option<String>>, number, expected| {
        assert_eq!(
            action.recv_timeout(wait).unwrap().as_deref(),
            Some("Set gain")
        );
        let view = handle.view();
        let desired = key.overrides(&view.session.project).unwrap();
        slot.start_cursor(&view).unwrap();
        slot.apply_parameters(desired);
        let cycle = Cycle {
            number,
            transport: Transport {
                frames: 128,
                ..Default::default()
            },
            deadline: Instant::now() + wait,
            frames: 128,
            events: &[],
        };
        assert!(
            plan.run(Some(track), None, &cycle, &[], &mut Vec::with_capacity(2))
                .is_some()
        );
        assert_eq!(live_gain(&mut slot), expected, "gain the helper played");
        assert_eq!(
            desired.get(&1),
            Some(&expected),
            "gain on the history cursor"
        );
    };
    check_cursor(handle.undo(), 1, loaded);
    check_cursor(handle.redo(), 2, 0.75);
}
