// ─── tests/conductor_tests.rs ────────────────────────────────────────────────
// The conductor applies transactions, keeps undo and the log, and lands
// bar-line transactions on the bar.  These tests play the clock's part by
// writing its position themselves.

use std::time::Duration;

use crate::command::{At, Author, Command, Created, Refusal, Session, Transaction};
use crate::conductor::{ClockMsg, ClockPorts, Handle, spawn};
use crate::model::{ClipId, LockTarget, TrackId};

const WAIT: Duration = Duration::from_secs(2);

fn tx(author: Author, at: At, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author,
        label: "test".into(),
        at,
        cmds,
    }
}

/// A conductor with track 0 and its playing one-bar clip 1.
fn started() -> (Handle, ClockPorts) {
    let (handle, ports, _) = spawn(Session::default(), Box::new(|_| true));
    let setup = tx(
        Author::User,
        At::Now,
        vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: None,
                notes: None,
                launch: Some(true),
            },
        ],
    );
    let done = handle.submit(setup).recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(
        done.created,
        [Created::Track(TrackId(0)), Created::Clip(ClipId(1))]
    );
    (handle, ports)
}

#[test]
fn a_native_edit_reaches_both_sides_of_a_bar_only_for_the_same_installation() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let plugin = "clap:sine";
    let install = || Command::SetInstrument {
        track,
        plugin: Some(plugin.into()),
    };
    let submit = |at, cmds| {
        h.submit(tx(Author::User, at, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    submit(At::Now, vec![Command::Play]);
    h.shared().clock.set(true, 3648.0);
    let pending = submit(At::NextBar, vec![Command::SetTempo { bpm: 115.0 }]);
    assert_eq!(pending.landing_bar, Some(3840));
    submit(At::Now, vec![install()]);
    publish_level(&h, track, plugin);

    let edit = |value| {
        h.native_edit(
            &h.view(),
            "Level".into(),
            Command::SetParam {
                track,
                plugin: plugin.into(),
                id: 7,
                value,
            },
            Some(0.5),
        );
        h.set_closing(false).recv_timeout(WAIT).unwrap();
        let view = h.view();
        [3648.0, 3840.0].map(|tick| {
            let instrument = view.project_at(tick).instrument(track).unwrap();
            instrument.params.get(&7).copied()
        })
    };
    assert_eq!(edit(0.75), [Some(0.75), Some(0.75)]);

    // The queued reinstall owns a different instrument, even with the same plugin key.
    let pending = submit(
        At::NextBar,
        vec![
            Command::SetInstrument {
                track,
                plugin: None,
            },
            install(),
        ],
    );
    assert_eq!(pending.landing_bar, Some(3840));
    submit(At::Now, vec![install()]);
    assert_eq!(edit(0.25), [Some(0.75), Some(0.25)]);
}

#[test]
fn an_immediate_owner_assignment_is_shared_only_when_both_sides_hired_the_player() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let set_owner = |owner: Option<&str>| Command::SetOwner {
        track,
        owner: owner.map(str::to_owned),
    };
    let submit = |at, cmd| {
        h.submit(tx(Author::User, at, vec![cmd]))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    let assignments = || {
        let view = h.view();
        [3648.0, 3840.0].map(|tick| {
            let t = view.project_at(tick).track(track).unwrap();
            assert_eq!(t.owner.as_deref(), Some("Drummer"));
            t.assignment.clone()
        })
    };

    submit(At::Now, Command::Play);
    h.shared().clock.set(true, 3648.0);
    assert_eq!(
        submit(At::NextBar, Command::SetTempo { bpm: 115.0 }).landing_bar,
        Some(3840)
    );
    submit(At::Now, set_owner(Some("Drummer")));
    let [playing, prepared] = assignments();
    assert!(std::sync::Arc::ptr_eq(&playing, &prepared));

    // Only the prepared side releases the player. The next immediate hire
    // leaves the still-playing side's original assignment intact.
    assert_eq!(submit(At::NextBar, set_owner(None)).landing_bar, Some(3840));
    submit(At::Now, set_owner(Some("Drummer")));
    let [still_playing, rehired] = assignments();
    assert!(std::sync::Arc::ptr_eq(&still_playing, &playing));
    assert!(!std::sync::Arc::ptr_eq(&still_playing, &rehired));
}

#[test]
fn native_gestures_cannot_cross_a_history_move() {
    let (h, _ports) = started();
    let old = h.view();
    assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
    let undone = h.view();
    h.native_edit(
        &old,
        "Late native gesture".into(),
        Command::SetTempo { bpm: 142.0 },
        None,
    );
    assert!(h.redo().recv_timeout(WAIT).unwrap().is_some());
    let current = h.view();
    h.native_edit(
        &undone,
        "Late on redo".into(),
        Command::SetTempo { bpm: 144.0 },
        None,
    );
    // Ordinary edits and a refused move leave a native gesture valid.
    h.submit(tx(
        Author::User,
        At::Now,
        vec![Command::SetTempo { bpm: 123.0 }],
    ))
    .recv_timeout(WAIT)
    .unwrap()
    .unwrap();
    assert!(h.redo().recv_timeout(WAIT).unwrap().is_none());
    h.native_edit(
        &current,
        "New native gesture".into(),
        Command::SetTempo { bpm: 145.0 },
        None,
    );
    assert_eq!(
        h.undo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("New native gesture")
    );
    assert_eq!(h.view().session.project.tempo.bpm, 123.0);
    assert!(!h.view().log.iter().any(|e| e.label.starts_with("Late")));
}

#[test]
fn a_native_knob_edit_stays_with_its_instrument_across_ordinary_revisions() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let plugin = "clap:sine";
    let install = || Command::SetInstrument {
        track,
        plugin: Some(plugin.into()),
    };
    let set_level = |value| Command::SetParam {
        track,
        plugin: plugin.into(),
        id: 7,
        value,
    };
    let submit = |cmds| {
        h.submit(tx(Author::User, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    submit(vec![install()]);
    publish_level(&h, track, plugin);
    let original = h.view();
    submit(vec![
        Command::SetInstrument {
            track,
            plugin: None,
        },
        install(),
    ]);
    let replacement = h.view();
    assert_eq!(original.cursor_revision, replacement.cursor_revision);
    h.native_edit(
        &original,
        "Old instrument".into(),
        set_level(0.25),
        Some(0.5),
    );
    h.set_closing(false).recv_timeout(WAIT).unwrap();
    assert_eq!(
        h.view().session.project.rev,
        replacement.session.project.rev
    );
    assert_eq!(h.view().history, replacement.history);

    submit(vec![Command::SetTempo { bpm: 149.0 }]);
    h.native_edit(
        &replacement,
        "Replacement instrument".into(),
        set_level(0.75),
        Some(0.5),
    );
    h.set_closing(false).recv_timeout(WAIT).unwrap();
    let view = h.view();
    let instrument = view
        .session
        .project
        .track(track)
        .unwrap()
        .instrument
        .as_ref()
        .unwrap();
    assert_eq!(instrument.params.get(&7), Some(&0.75));
}

#[test]
fn closing_freezes_native_parameter_edits_at_the_current_cursor() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let plugin = "clap:sine";
    h.submit(tx(
        Author::User,
        At::Now,
        vec![Command::SetInstrument {
            track,
            plugin: Some(plugin.into()),
        }],
    ))
    .recv_timeout(WAIT)
    .unwrap()
    .unwrap();
    publish_level(&h, track, plugin);
    let set_level = |value| Command::SetParam {
        track,
        plugin: plugin.into(),
        id: 7,
        value,
    };
    h.submit(tx(Author::User, At::Now, vec![set_level(0.5)]))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let level = |view: &crate::conductor::View| {
        let track = view.session.project.track(track).unwrap();
        track.instrument.as_ref().unwrap().params.get(&7).copied()
    };
    h.set_closing(true).recv_timeout(WAIT).unwrap();
    let frozen = h.view();
    assert_eq!(level(&frozen), Some(0.5));
    h.native_edit(&frozen, "Late gain".into(), set_level(0.75), Some(0.5));
    // Both requests share the same FIFO. The reply acknowledges that the edit was handled.
    h.set_closing(false).recv_timeout(WAIT).unwrap();
    let after = h.view();
    assert_eq!(
        level(&after),
        Some(0.5),
        "late native edit changed the frozen parameter"
    );
    assert_eq!(after.session.project.rev, frozen.session.project.rev);
    assert_eq!(after.history_cursor, frozen.history_cursor);
    assert_eq!(after.history, frozen.history);
}

/// The latest snapshot the conductor handed to the clock.
fn last_snapshot(
    ports: &mut ClockPorts,
) -> Option<Box<crate::sequencer::render::PlaybackSnapshot>> {
    let mut last = None;
    while let Ok(msg) = ports.from_conductor.pop() {
        if let ClockMsg::Snapshot(snap) = msg {
            last = Some(snap);
        }
    }
    last
}

#[test]
fn bar_lines_are_found_strictly_ahead() {
    let next_bar = |tick, _| crate::model::Project::default().meter().next_bar(tick);
    assert_eq!(next_bar(0.0, 3840), 3840);
    assert_eq!(next_bar(3839.9, 3840), 3840);
    assert_eq!(next_bar(3840.0, 3840), 7680);
}

#[test]
fn a_transaction_is_applied_published_and_logged() {
    let (handle, mut ports) = started();
    let view = handle.view();
    assert_eq!(view.session.project.rev, 1);
    assert_eq!(view.session.project.tracks[0].name, "Bass");
    assert_eq!(view.undo.as_deref(), Some("test"));
    assert_eq!(view.log.len(), 1);
    let snap = last_snapshot(&mut ports).unwrap();
    assert_eq!(snap.tracks.len(), 1);
    assert_eq!(snap.switch_at, None);
}

#[test]
fn a_refused_transaction_changes_nothing_and_says_why() {
    let (handle, _ports) = started();
    let outcome = handle
        .submit(tx(
            Author::Api,
            At::Now,
            vec![Command::Lock {
                target: LockTarget::Track(TrackId(0)),
            }],
        ))
        .recv_timeout(WAIT)
        .unwrap();
    assert_eq!(outcome.unwrap_err(), Refusal::UserOnly);
    let view = handle.view();
    assert_eq!(view.session.project.rev, 1);
    assert_eq!(view.log.len(), 1);
}

#[test]
fn recording_refuses_an_unavailable_audio_source_before_transport_starts() {
    use crate::model::{AudioInput, InputMonitor};
    let (handle, _ports) = started();
    let track = TrackId(2);
    let send = |cmds| {
        handle
            .submit(tx(Author::User, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
    };
    send(vec![
        Command::AddAudioTrack {
            name: "Vocals".into(),
            role: None,
        },
        Command::SetAudioInput {
            track,
            input: Some(AudioInput {
                device: "unavailable".into(),
                channel: 1,
                stereo: false,
                monitor: InputMonitor::Off,
            }),
        },
        Command::ArmTrack { track, armed: true },
    ])
    .unwrap();
    let refused = send(vec![Command::RecordTimeline {
        start: Some(Default::default()),
    }])
    .unwrap_err();
    assert!(
        matches!(refused, Refusal::Invalid(ref why) if why.contains("Vocals") && why.contains("audio input")),
        "{refused:?}"
    );
    let view = handle.view();
    assert!(!view.session.perf.playing);
    assert!(view.session.perf.timeline_pass.is_none());
}

#[test]
fn an_audio_input_change_invalidates_an_older_channel_edit_on_the_same_track() {
    use crate::model::{AudioInput, InputMonitor};
    let (handle, _ports) = started();
    let track = TrackId(2);
    let source = |device: &str, channel| AudioInput {
        device: device.into(),
        channel,
        stereo: false,
        monitor: InputMonitor::Auto,
    };
    let choose = |input| Command::SetAudioInput {
        track,
        input: Some(input),
    };
    let send = |cmd| {
        handle
            .submit(tx(Author::User, At::Now, vec![cmd]))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    send(Command::AddAudioTrack {
        name: "Vocals".into(),
        role: None,
    });
    send(choose(source("A", 1)));
    let before = handle.view();
    let original = before.session.perf.arming.audio[&track].clone();
    send(choose(source("B", 1)));
    assert_eq!(
        handle.view().session.project.rev,
        before.session.project.rev
    );
    let result = handle
        .submit_session_checked(
            before.epoch(),
            tx(Author::User, At::Now, vec![choose(source("A", 3))]),
            "Audio input changed",
            move |s| s.perf.arming.audio.get(&track) == Some(&original),
        )
        .recv_timeout(WAIT)
        .unwrap();
    assert!(matches!(result, Err(Refusal::Invalid(_))));
    assert_eq!(
        handle.view().session.perf.arming.audio[&track],
        source("B", 1)
    );
}

#[test]
fn input_choices_follow_track_identity_across_undo_but_not_number_reuse() {
    use crate::model::RecordInput;
    let (handle, _ports) = started();
    let track = TrackId(0);
    let submit = |cmds| {
        handle
            .submit(tx(Author::User, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    submit(vec![
        Command::SetRecordInput {
            track,
            input: RecordInput::Routed,
        },
        Command::ArmTrack { track, armed: true },
    ]);
    assert_eq!(handle.view().history.len(), 1);
    submit(vec![Command::SetTempo { bpm: 96.0 }]);
    assert!(handle.undo().recv_timeout(WAIT).unwrap().is_some());
    let armed = handle.view();
    assert!(armed.session.perf.armed(track));
    assert_eq!(armed.session.perf.arming.input(track), &RecordInput::Routed);
    assert!(handle.undo().recv_timeout(WAIT).unwrap().is_some());
    submit(vec![Command::AddTrack {
        name: "Replacement".into(),
        role: None,
    }]);
    let replacement = handle.view();
    assert_eq!(replacement.session.project.tracks[0].id, track);
    assert!(!replacement.session.perf.has_armed());
    assert_eq!(
        replacement.session.perf.arming.input(track),
        &RecordInput::Free
    );
}

#[test]
fn arming_does_not_consume_undo_or_follow_a_reused_track_number() {
    let (handle, _ports) = started();
    let submit = |cmd| {
        handle
            .submit(tx(Author::User, At::Now, vec![cmd]))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    let track = TrackId(0);
    submit(Command::Record { track: Some(track) });
    assert_eq!(handle.view().session.perf.record, Some(track));
    assert_eq!(handle.view().history.len(), 1);
    submit(Command::SetTempo { bpm: 96.0 });
    assert!(handle.undo().recv_timeout(WAIT).unwrap().is_some());
    assert_eq!(handle.view().session.perf.record, Some(track));
    assert!(handle.undo().recv_timeout(WAIT).unwrap().is_some());
    assert_eq!(handle.view().session.perf.record, None);
    submit(Command::AddTrack {
        name: "Replacement".into(),
        role: None,
    });
    assert_eq!(handle.view().session.project.tracks[0].id, track);
    assert_eq!(handle.view().session.perf.record, None);
}

#[test]
fn undo_and_redo_move_to_new_revisions() {
    let (handle, _ports) = started();
    handle
        .submit(tx(
            Author::Mcp,
            At::Now,
            vec![Command::SetTempo { bpm: 90.0 }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let committed = handle.view();
    assert_eq!(committed.history_cursor, 2);
    let [first, second] = committed.history.as_slice() else {
        panic!("one history step per committed edit");
    };
    assert_eq!(first.parent, None);
    assert_eq!(second.parent, Some(first.id));
    assert_eq!(second.author, Author::Mcp);
    assert_eq!(second.label, "test");
    assert_eq!(
        handle.undo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("test")
    );
    let view = handle.view();
    assert_eq!(view.history, committed.history);
    assert_eq!(view.history_cursor, 1);
    assert_eq!(view.session.project.tempo.bpm, 120.0);
    assert_eq!(view.session.project.rev, 3, "undo is a new revision");
    assert_eq!(
        handle.redo().recv_timeout(WAIT).unwrap().as_deref(),
        Some("test")
    );
    assert_eq!(handle.view().history, committed.history);
    assert_eq!(handle.view().history_cursor, 2);
    assert_eq!(handle.view().session.project.tempo.bpm, 90.0);
    assert_eq!(handle.view().session.project.rev, 4);
    // The next edit continues from there.
    let done = handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::SetSwing { swing: 0.5 }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(done.rev, 5);
}

#[test]
fn a_bar_line_transaction_applies_at_once_while_stopped() {
    let (handle, _ports) = started();
    let done = handle
        .submit(tx(
            Author::User,
            At::NextBar,
            vec![Command::SetTempo { bpm: 100.0 }],
        ))
        .recv_timeout(WAIT)
        .unwrap();
    assert!(done.is_ok());
}

#[test]
fn a_bar_line_transaction_waits_for_its_bar_and_switches_on_it() {
    let (handle, mut ports) = started();
    // Playing at 120 BPM: a bar is 2 s.  Far from the next bar line ...
    handle.shared().clock.set(true, 1000.0);
    let outcome = handle.submit(tx(
        Author::Agent("Producer".into()),
        At::NextBar,
        vec![Command::SetTempo { bpm: 128.0 }],
    ));
    wait_for_view(&handle, |v| v.upcoming.is_some());
    assert!(outcome.try_recv().is_err(), "applied too early");
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
    last_snapshot(&mut ports);
    // ... then 100 ms before it (ticks: 0.1 s × 1920 ticks/s = 192).
    handle.shared().clock.set(true, 3840.0 - 192.0);
    let done = outcome.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(done.rev, 2);
    let snap = last_snapshot(&mut ports).unwrap();
    assert_eq!(snap.switch_at, Some(3840));
    assert_eq!(snap.tempo.bpm, 128.0);
    let view = handle.view();
    assert_eq!(view.project_at(3839.9).tempo.bpm, 120.0);
    assert_eq!(view.project_at(3840.0).tempo.bpm, 128.0);
}

#[test]
fn a_checked_bar_edit_preserves_timing_and_refuses_a_replaced_target_without_history() {
    for replace in [false, true] {
        let (handle, mut ports) = started();
        let latest = handle.view();
        let track = latest.session.project.tracks[0].clone();
        handle.shared().clock.set(true, 1000.0);
        let change = handle.submit_checked(
            latest.epoch(),
            tx(
                Author::User,
                At::NextBar,
                vec![Command::RenameTrack {
                    track: track.id,
                    name: "Result".into(),
                }],
            ),
            "the track changed",
            move |p| {
                p.track(track.id)
                    .is_some_and(|t| std::sync::Arc::ptr_eq(&track, t))
            },
        );
        wait_for_view(&handle, |v| {
            v.upcoming
                .as_ref()
                .is_some_and(|u| u.project.tracks[0].name == "Result")
        });
        assert!(change.try_recv().is_err());
        if replace {
            handle
                .submit(tx(
                    Author::User,
                    At::Now,
                    vec![Command::RenameTrack {
                        track: TrackId(0),
                        name: "Other".into(),
                    }],
                ))
                .recv_timeout(WAIT)
                .unwrap()
                .unwrap();
            assert!(handle.view().upcoming.is_none());
        }
        let rev = handle.view().session.project.rev;
        let history = handle.view().history_cursor;
        last_snapshot(&mut ports);
        handle.shared().clock.set(true, 3840.0 - 192.0);
        let result = change.recv_timeout(WAIT).unwrap();
        if replace {
            assert_eq!(result.unwrap_err().to_string(), "the track changed");
            assert_eq!(handle.view().history_cursor, history);
            assert_eq!(handle.view().session.project.rev, rev);
            assert_eq!(handle.view().session.project.tracks[0].name, "Other");
        } else {
            assert_eq!(result.unwrap().landing_bar, Some(3840));
            assert_eq!(handle.view().history_cursor, history + 1);
            assert_ne!(handle.view().project_at(3839.0).tracks[0].name, "Result");
            assert_eq!(handle.view().project_at(3840.0).tracks[0].name, "Result");
        }
    }
}

/// Poll the conductor without moving its clock or submitting another request.
pub(super) fn wait_for_view(handle: &Handle, ready: impl Fn(&crate::conductor::View) -> bool) {
    let start = std::time::Instant::now();
    while !ready(&handle.view()) {
        assert!(
            start.elapsed() < WAIT,
            "the expected view was not published"
        );
        std::thread::yield_now();
    }
}

#[test]
fn upcoming_combines_the_queue_and_stays_visible_until_the_audible_bar() {
    let (handle, _ports) = started();
    let clock = &handle.shared().clock;
    clock.set(true, 1000.0);
    let agent = Author::Agent("Producer".into());
    let tempo = handle.submit(tx(
        agent.clone(),
        At::NextBar,
        vec![Command::SetTempo { bpm: 97.0 }],
    ));
    let swing = handle.submit(tx(
        Author::Api,
        At::NextBar,
        vec![Command::SetSwing { swing: 0.25 }],
    ));
    wait_for_view(&handle, |v| {
        v.upcoming.as_ref().is_some_and(|p| p.authors.len() == 2)
    });
    let view = handle.view();
    let preview = view.upcoming.as_ref().unwrap();
    assert_eq!(preview.landing_bar, 3840);
    assert_eq!(preview.authors, [agent, Author::Api]);
    assert_eq!(
        (preview.project.tempo.bpm, preview.project.tempo.swing),
        (97.0, 0.25)
    );
    assert_eq!(view.session.project.tempo.bpm, 120.0);
    assert_eq!(view.log.len(), 1);
    clock.set(true, 3648.0);
    assert_eq!(
        tempo.recv_timeout(WAIT).unwrap().unwrap().landing_bar,
        Some(3840)
    );
    swing.recv_timeout(WAIT).unwrap().unwrap();
    let before_bar = handle.view();
    assert_eq!(
        before_bar.upcoming.as_ref().unwrap().authors,
        preview.authors
    );
    assert_eq!(before_bar.session.project, preview.project);
    assert_eq!(before_bar.project_at(3648.0).tempo.bpm, 120.0);
    // A block that ends on the line has not played it yet; one past it has.
    clock.set(true, 3840.5);
    wait_for_view(&handle, |v| v.upcoming.is_none());
    assert_eq!(handle.view().project_at(3840.0), &preview.project);
}

#[test]
fn a_change_queued_too_late_previews_the_following_bar() {
    let (handle, _ports) = started();
    let clock = &handle.shared().clock;
    clock.set(true, 3839.0);
    let result = handle.submit(tx(
        Author::Api,
        At::NextBar,
        vec![Command::SetTempo { bpm: 100.0 }],
    ));
    wait_for_view(&handle, |v| v.upcoming.is_some());
    assert_eq!(handle.view().upcoming.as_ref().unwrap().landing_bar, 7680);
    clock.set(true, 7500.0);
    assert_eq!(
        result.recv_timeout(WAIT).unwrap().unwrap().landing_bar,
        Some(7680)
    );
}

#[test]
fn a_scene_launch_from_the_window_or_api_uses_the_next_bar() {
    use crate::model::SceneId;
    let (handle, mut ports) = started();
    let scene = SceneId(2);
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![
                Command::AddScene {
                    name: "Chorus".into(),
                },
                Command::Play,
                Command::SetSceneClip {
                    scene,
                    track: TrackId(0),
                    clip: Some(ClipId(1)),
                },
            ],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    handle.shared().clock.set(true, 1000.0);
    let launch = handle.submit(tx(
        Author::User,
        At::Now,
        vec![Command::LaunchScene { scene }],
    ));
    wait_for_view(&handle, |v| v.upcoming.is_some());
    assert!(launch.try_recv().is_err());
    last_snapshot(&mut ports);
    handle.shared().clock.set(true, 3840.0 - 192.0);
    launch.recv_timeout(WAIT).unwrap().unwrap();
    let snap = last_snapshot(&mut ports).unwrap();
    assert_eq!(snap.switch_at, Some(3840));
    assert_eq!(snap.tracks[0].launch, 3840);
    // A mix or note edit in the look-ahead window must not silence the
    // current clip or play the new scene early.
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::SetSwing { swing: 0.25 }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let Ok(ClockMsg::BeforeBar { now, on_bar }) = ports.from_conductor.pop() else {
        panic!("both sides of the launch must be updated")
    };
    assert_eq!((now.tracks[0].launch, on_bar.tracks[0].launch), (0, 3840));
    assert_eq!((now.tempo.swing, on_bar.tempo.swing), (0.25, 0.25));
    assert_eq!(on_bar.switch_at, Some(3840));
}

#[test]
fn locks_are_checked_when_a_bar_line_transaction_lands() {
    let (handle, _ports) = started();
    handle.shared().clock.set(true, 1000.0);
    let agent = handle.submit(tx(
        Author::Agent("Producer".into()),
        At::NextBar,
        vec![Command::WriteNotes {
            clip: ClipId(1),
            notes: vec![],
        }],
    ));
    wait_for_view(&handle, |v| v.upcoming.is_some());
    // The user locks the clip while the agent's change waits.
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::Lock {
                target: LockTarget::Clip(ClipId(1)),
            }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert!(
        handle.view().upcoming.is_none(),
        "the lock invalidated the preview"
    );
    handle.shared().clock.set(true, 3840.0 - 192.0);
    let outcome = agent.recv_timeout(WAIT).unwrap();
    assert_eq!(
        outcome.unwrap_err(),
        Refusal::Locked(LockTarget::Clip(ClipId(1)))
    );
}

#[test]
fn count_in_only_holds_an_armed_start_by_the_musician() {
    let (handle, _ports) = started();
    let click = &handle.shared().metronome;
    let run = |who, cmds| {
        handle
            .submit(tx(who, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        click.accepts(std::time::Instant::now())
    };
    click.set_count_bars(2);
    assert!(run(Author::User, vec![Command::Play]));
    assert!(!run(
        Author::User,
        vec![
            Command::Stop,
            Command::Record {
                track: Some(TrackId(0))
            }
        ]
    ));
    assert!(run(Author::Api, vec![Command::Play]));
    assert!(!run(Author::User, vec![Command::Stop]));
    assert!(!run(Author::User, vec![Command::Play]));
    assert!(!run(Author::User, vec![Command::Stop]));
    click.set_count_bars(0);
    assert!(run(Author::User, vec![Command::Play]));
}

fn record_scene(handle: &Handle, author: Author) {
    handle
        .submit(tx(
            author,
            At::Now,
            vec![
                Command::AddScene {
                    name: "Verse".into(),
                },
                Command::ArmTrack {
                    track: TrackId(0),
                    armed: true,
                },
                Command::RecordScene {
                    scene: Some(crate::model::SceneId(2)),
                },
            ],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
}

#[test]
fn explicit_scene_recording_counts_in_for_a_controller_as_well_as_the_window() {
    for author in [Author::User, Author::Api, Author::Osc] {
        let (handle, _ports) = started();
        let click = &handle.shared().metronome;
        click.set_count_bars(1);
        record_scene(&handle, author);
        assert!(handle.view().session.perf.scene_pass.is_some());
        assert!(!click.accepts(std::time::Instant::now()));
    }
}

fn render_ahead_of_recording(handle: &Handle, end: f64) {
    use crate::conductor::Anchor;
    let clock = &handle.shared().clock;
    let edge = Anchor {
        at: std::time::Instant::now() + WAIT,
        tick: end,
        rate: 100.,
        end: None,
    };
    clock.set_anchor(edge);
    clock.set(true, end);
    // Let the conductor observe the rendered boundary before it is heard.
    let _wake = handle.set_closing(false);
    handle.set_closing(false).recv_timeout(WAIT).unwrap();
    assert!(handle.view().session.perf.recording());
    clock.set_anchor(Anchor {
        at: std::time::Instant::now(),
        ..edge
    });
}

#[test]
fn an_empty_slot_finishes_at_the_last_whole_bar_that_fits() {
    let (handle, _ports) = started();
    handle.user("Meter", Command::SetMeter { num: 3, den: 4 });
    record_scene(&handle, Author::User);
    let bar = 3 * crate::model::PPQ;
    let limit = crate::command::MAX_CLIP_TICKS / bar * bar;
    render_ahead_of_recording(&handle, f64::from(limit));
    wait_for_view(&handle, |v| v.session.perf.scene_pass.is_none());
    assert!(handle.view().session.perf.playing);
}

#[test]
fn play_and_stop_reach_the_clock() {
    let (handle, mut ports) = started();
    handle.user("Play", Command::Play);
    handle.user("Stop", Command::Stop);
    let deadline = std::time::Instant::now() + WAIT;
    let mut seen = Vec::new();
    while seen.len() < 2 && std::time::Instant::now() < deadline {
        match ports.from_conductor.pop() {
            Ok(ClockMsg::Play {
                from_tick,
                count_in: None,
            }) => seen.push(format!("play {from_tick}")),
            Ok(ClockMsg::Play {
                count_in: Some(_), ..
            }) => panic!("a clock start cannot count in"),
            Ok(ClockMsg::Stop) => seen.push("stop".to_string()),
            Ok(ClockMsg::Snapshot(_) | ClockMsg::BeforeBar { .. }) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert_eq!(seen, ["play 0", "stop"]);
}

// ─── transactions prepared on a copy ──────────────────────────────────────────

/// An agent's turn as it leaves staging: it adds a clip to track 0 and then
/// writes into the clip id its private copy handed out (2).
fn staged_turn() -> (Transaction, Vec<Created>) {
    let note = crate::command::NoteSpec {
        start: 0,
        len: 240,
        pitch: 36,
        vel: None,
        prob: None,
        ratchet: None,
        cond: None,
    };
    let turn = tx(
        Author::Agent("Producer".into()),
        At::NextBar,
        vec![
            Command::AddClip {
                track: TrackId(0),
                name: Some("Agent".into()),
                bars: None,
                notes: None,
                launch: None,
            },
            Command::WriteNotes {
                clip: ClipId(2),
                notes: vec![note],
            },
        ],
    );
    (turn, vec![Created::Clip(ClipId(2))])
}

fn user_adds_a_clip(handle: &Handle) -> ClipId {
    let add = Command::AddClip {
        track: TrackId(0),
        name: Some("Mine".into()),
        bars: None,
        notes: None,
        launch: None,
    };
    let done = handle
        .submit(tx(Author::User, At::Now, vec![add]))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    match done.created[..] {
        [Created::Clip(id)] => id,
        _ => panic!("expected one clip, got {:?}", done.created),
    }
}

fn notes_in(handle: &Handle, clip: ClipId) -> Option<usize> {
    let view = handle.view();
    view.session.project.clip(clip).map(|(_, c)| c.notes.len())
}

#[test]
fn a_prepared_turn_is_refused_whole_when_its_ids_moved_and_the_users_edit_stays() {
    let (handle, _ports) = started();
    handle.shared().clock.set(true, 1000.0);
    let (turn, expect) = staged_turn();
    let agent = handle.submit_expecting(turn, expect, 0);
    // While the turn waits for its bar, the user adds a clip: it takes id 2,
    // the id the turn's second command writes into.
    assert_eq!(user_adds_a_clip(&handle), ClipId(2));
    let rev = handle.view().session.project.rev;
    handle.shared().clock.set(true, 3840.0 - 192.0);
    let refusal = agent.recv_timeout(WAIT).unwrap().unwrap_err();
    assert!(
        matches!(&refusal, Refusal::Invalid(why) if why.contains("changed while")),
        "{refusal}"
    );
    assert_eq!(
        notes_in(&handle, ClipId(2)),
        Some(0),
        "the user's clip is untouched"
    );
    assert_eq!(
        notes_in(&handle, ClipId(3)),
        None,
        "none of the turn was applied"
    );
    assert_eq!(handle.view().session.project.rev, rev);
}

#[test]
fn a_prepared_turn_lands_when_what_happened_meanwhile_created_nothing() {
    let (handle, _ports) = started();
    handle.shared().clock.set(true, 1000.0);
    let (turn, expect) = staged_turn();
    let agent = handle.submit_expecting(turn, expect.clone(), 0);
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::SetTempo { bpm: 100.0 }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    // At 100 BPM a tick is 1/1600 s: 160 ticks are 100 ms before the bar.
    handle.shared().clock.set(true, 3840.0 - 160.0);
    let done = agent.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(done.created, expect);
    assert_eq!(notes_in(&handle, ClipId(2)), Some(1));
}

#[test]
fn stopping_the_transport_lands_a_waiting_turn_with_its_guard_intact() {
    let (handle, _ports) = started();
    handle.shared().clock.set(true, 1000.0);
    let (turn, expect) = staged_turn();
    let agent = handle.submit_expecting(turn, expect, 0);
    user_adds_a_clip(&handle);
    // The clock stops before the bar line arrives: waiting work is applied
    // at once, and still must not write into the user's clip.
    handle.shared().clock.set(false, 1000.0);
    assert!(agent.recv_timeout(WAIT).unwrap().is_err());
    assert_eq!(notes_in(&handle, ClipId(2)), Some(0));
}

#[test]
fn a_prepared_turn_applies_at_once_while_stopped_if_it_creates_what_it_expected() {
    let (handle, _ports) = started();
    let (turn, expect) = staged_turn();
    let wrong = vec![Created::Clip(ClipId(9))];
    assert!(
        handle
            .submit_expecting(turn.clone(), wrong, 0)
            .recv_timeout(WAIT)
            .unwrap()
            .is_err()
    );
    assert_eq!(notes_in(&handle, ClipId(2)), None);
    let done = handle
        .submit_expecting(turn, expect, 0)
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(done.created, [Created::Clip(ClipId(2))]);
    assert_eq!(notes_in(&handle, ClipId(2)), Some(1));
}

#[test]
fn empty_agent_turn_gets_a_landing_bar_without_undo_or_a_revision() {
    let (h, _ports) = started();
    let before = h.view();
    h.shared().clock.set(true, 3840.0 - 192.0);
    let receipt = h
        .submit_expecting(
            tx(Author::Agent("Producer".into()), At::NextBar, vec![]),
            vec![],
            0,
        )
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.landing_bar, Some(3840));
    assert_eq!(receipt.rev, before.session.project.rev);
    assert!(receipt.created.is_empty());
    assert_eq!(h.view().undo, before.undo);
    assert_eq!(h.view().log.len(), before.log.len());
    h.shared().clock.set(false, 0.0);
    let stopped = h
        .submit_expecting(
            tx(Author::Agent("Producer".into()), At::NextBar, vec![]),
            vec![],
            0,
        )
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(stopped.landing_bar, None);
}

#[test]
fn hardware_wait_requires_a_heard_block_even_if_render_ahead_crossed_the_bar() {
    use crate::conductor::Anchor;
    use std::time::Instant;

    let (h, _ports) = started();
    let clock = &h.shared().clock;
    let now = Instant::now();
    clock.set(true, 4012.0);
    // Extrapolating the last pre-bar block would reach the bar, but no
    // post-bar block has actually been observed.
    clock.set_anchor(Anchor {
        at: now - Duration::from_secs(1),
        tick: 3840.0 - 1e-8,
        rate: 1920.0,
        end: None,
    });
    assert!(clock.anchor().unwrap().tick_at(Instant::now()) >= 3840.0);
    assert!(h.wait_for_audible_bar(3840, Duration::ZERO).is_err());
    let future = now + Duration::from_secs(1);
    clock.set_anchor(Anchor {
        at: future,
        tick: 3840.0,
        rate: 960.0,
        end: None,
    });
    assert!(
        h.wait_for_audible_bar(3840, Duration::from_millis(2))
            .is_err()
    );
    // During a backward seek the old anchor can briefly outlive the new
    // render position. Never dispatch against it.
    clock.set(true, 240.0);
    clock.set_anchor(Anchor {
        at: now,
        tick: 3840.0,
        rate: 960.0,
        end: None,
    });
    assert!(h.wait_for_audible_bar(3840, Duration::ZERO).is_err());
    clock.set(true, 4012.0);
    assert!(h.wait_for_audible_bar(3840, Duration::ZERO).is_ok());

    clock.set(false, 250.0);
    assert!(h.wait_for_audible_bar(3840, Duration::ZERO).is_err());
    clock.set_anchor(Anchor {
        at: future,
        tick: 250.0,
        rate: 0.0,
        end: None,
    });
    assert!(h.wait_for_audible_bar(3840, Duration::ZERO).is_err());
    clock.set_anchor(Anchor {
        at: now,
        tick: 250.0,
        rate: 0.0,
        end: None,
    });
    assert!(h.wait_for_audible_bar(3840, Duration::ZERO).is_ok());
}

// ─── opening another project ──────────────────────────────────────────────────

/// Another project: track 0 "Lead" with clip 1 launched.  Its performance
/// also claims to be playing and to have clip 1 launched on a track that
/// does not exist, as a file from elsewhere might.
fn another_session() -> Session {
    use crate::command::apply_tx;
    let setup = tx(
        Author::User,
        At::Now,
        vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: None,
                notes: None,
                launch: Some(true),
            },
        ],
    );
    let mut session = apply_tx(Session::default(), &setup, 0).unwrap().session;
    session.perf.playing = true;
    let stray = crate::model::Active {
        clip: ClipId(1),
        launch: 99,
    };
    session.perf.active.insert(TrackId(7), stray);
    session
}

fn saved_state() -> crate::engine::supervisor::Seed {
    let slot = crate::engine::supervisor::SlotKey::Instrument { track: TrackId(0) };
    (slot, "clap:test.synth".into(), vec![1, 2, 3])
}

#[test]
fn opening_a_project_replaces_the_session_and_goes_on_counting() {
    let (handle, mut ports) = started();
    assert_eq!(handle.view().epoch(), 0);
    last_snapshot(&mut ports);
    let rev = handle
        .open(
            another_session(),
            vec![saved_state()],
            Author::User,
            "Open \"Other\"",
        )
        .recv_timeout(WAIT)
        .unwrap();
    // The file's own revision does not matter: the count goes on.
    assert_eq!(rev, 2);
    let view = handle.view();
    let project = &view.session.project;
    assert_eq!((project.rev, project.tracks[0].name.as_str()), (2, "Lead"));
    // Of what played only the launched clips that exist come along.
    let perf = &view.session.perf;
    assert!(!perf.playing && perf.song.is_none() && perf.record.is_none());
    let launched: Vec<_> = perf.active.iter().collect();
    let first = crate::model::Active {
        clip: ClipId(1),
        launch: 0,
    };
    assert_eq!(launched, [(&TrackId(0), &first)]);
    // Undo starts afresh, the log says what happened, and the plugins'
    // states travel with the view.
    assert!(view.history.is_empty());
    assert_eq!(view.history_cursor, 0);
    assert_eq!((view.undo.as_deref(), view.redo.as_deref()), (None, None));
    assert_eq!(handle.undo().recv_timeout(WAIT).unwrap(), None);
    let last = view.log.last().unwrap();
    assert_eq!((last.rev, last.label.as_str()), (2, "Open \"Other\""));
    let opened = view.opened.as_ref().unwrap();
    assert_eq!(
        (opened.rev, opened.states.as_slice()),
        (2, &[saved_state()][..])
    );
    assert_eq!(view.epoch(), 2);
    assert_eq!(format!("{opened:?}"), "Opened { rev: 2, states: 1 }");
    let snap = last_snapshot(&mut ports).unwrap();
    assert_eq!((snap.tracks.len(), snap.switch_at), (1, None));

    // The next change is revision 3 and one undo step.
    let change = tx(Author::User, At::Now, vec![Command::SetTempo { bpm: 90.0 }]);
    let done = handle.submit(change).recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(done.rev, 3);
    assert_eq!(handle.view().history[0].parent, None);
    assert_eq!(handle.view().epoch(), 2, "an edit is not another project");

    // A new project is the same request without states.
    let rev = handle
        .open(Session::default(), Vec::new(), Author::User, "New project")
        .recv_timeout(WAIT)
        .unwrap();
    let view = handle.view();
    assert_eq!((rev, view.epoch()), (4, 4));
    assert!(view.session.project.tracks.is_empty());
    assert!(view.opened.as_ref().unwrap().states.is_empty());
    assert_eq!(view.undo, None);
}

#[test]
fn project_wakeup_observes_the_external_open_after_publication() {
    let (handle, _ports) = started();
    let handle = std::sync::Arc::new(handle);
    let reader = std::sync::Arc::downgrade(&handle);
    let (send, wakes) = crossbeam_channel::unbounded();
    handle.on_project_opened(move || {
        let epoch = reader.upgrade().unwrap().view().epoch();
        send.send(epoch).unwrap();
    });

    let change = tx(Author::Api, At::Now, vec![Command::SetTempo { bpm: 90.0 }]);
    let rev = handle
        .submit(change)
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap()
        .rev;
    let (journal, _events) = crossbeam_channel::unbounded();
    let open = |expected| {
        handle
            .open_folder(
                expected,
                another_session(),
                Vec::new(),
                Author::Api,
                "Open",
                journal.clone(),
                None,
            )
            .recv_timeout(WAIT)
            .unwrap()
    };
    assert!(open(rev - 1).is_err());
    assert!(wakes.is_empty());

    let new_epoch = open(rev).unwrap();
    // The guarded Open replies after the callback returns.
    assert_eq!(wakes.try_iter().collect::<Vec<_>>(), [new_epoch]);
}

#[test]
fn opening_refuses_what_waited_for_a_bar_and_stops_playback() {
    let (handle, mut ports) = started();
    handle.user("Play", Command::Play);
    handle.shared().clock.set(true, 1000.0);
    let waiting = handle.submit(tx(
        Author::Agent("Producer".into()),
        At::NextBar,
        vec![Command::SetTempo { bpm: 128.0 }],
    ));
    wait_for_view(&handle, |v| v.upcoming.is_some());
    assert!(waiting.try_recv().is_err());
    handle
        .open(another_session(), Vec::new(), Author::Api, "Open \"Other\"")
        .recv_timeout(WAIT)
        .unwrap();
    // The turn was prepared for the project that went.
    let refused = waiting.recv_timeout(WAIT).unwrap().unwrap_err();
    assert_eq!(refused, Refusal::Invalid(crate::conductor::REPLACED.into()));
    let view = handle.view();
    assert_eq!(view.session.project.tempo.bpm, 120.0);
    assert!(!view.session.perf.playing);
    assert_eq!(view.log.last().unwrap().author, Author::Api);
    assert!(view.upcoming.is_none());
    // The clock is told to stop after it got the new project.
    let deadline = std::time::Instant::now() + WAIT;
    let mut stopped = false;
    while !stopped && std::time::Instant::now() < deadline {
        match ports.from_conductor.pop() {
            Ok(ClockMsg::Stop) => stopped = true,
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert!(stopped, "the clock was not told to stop");
    // Reaching the bar line later lands nothing of the old project.
    handle.shared().clock.set(false, 0.0);
    // The conductor checks pending edits between requests. Wait for a complete pass.
    let _wake = handle.set_closing(false);
    handle.set_closing(false).recv_timeout(WAIT).unwrap();
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
}

#[test]
fn edits_and_undo_from_an_old_window_frame_leave_the_new_song_alone() {
    let (handle, _ports) = started();
    let old = handle.in_epoch(handle.view().epoch());
    handle
        .open(Session::default(), Vec::new(), Author::User, "New")
        .recv_timeout(WAIT)
        .unwrap();
    let tempo = |bpm| tx(Author::User, At::Now, vec![Command::SetTempo { bpm }]);
    let current = handle.in_epoch(handle.view().epoch());
    current
        .submit(tempo(90.0))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    old.user("Old tempo drag", Command::SetTempo { bpm: 200.0 });
    old.send(tempo(180.0));
    assert!(
        old.submit(tempo(160.0))
            .recv_timeout(WAIT)
            .unwrap()
            .is_err()
    );
    assert!(old.undo().recv_timeout(WAIT).unwrap().is_none());
    assert_eq!(handle.view().session.project.tempo.bpm, 90.0);
    assert!(current.undo().recv_timeout(WAIT).unwrap().is_some());
    assert!(old.redo().recv_timeout(WAIT).unwrap().is_none());
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
}

#[test]
fn what_was_prepared_for_a_project_that_went_is_refused() {
    let (handle, _ports) = started();
    let tempo = |bpm| {
        tx(
            Author::Agent("Producer".into()),
            At::Now,
            vec![Command::SetTempo { bpm }],
        )
    };
    let before = handle.view().epoch();
    // Prepared for the open project: applied.
    let outcome = handle.submit_in(before, tempo(100.0));
    outcome.recv_timeout(WAIT).unwrap().unwrap();
    let opened = handle
        .open(another_session(), Vec::new(), Author::User, "Open")
        .recv_timeout(WAIT)
        .unwrap();
    // Prepared before the open, arriving after it: refused, with or
    // without ids it expected to create.
    let late = handle.submit_in(before, tempo(140.0));
    let refused = late.recv_timeout(WAIT).unwrap().unwrap_err();
    assert_eq!(refused, Refusal::Invalid(crate::conductor::REPLACED.into()));
    let late = handle.submit_expecting(tempo(140.0), Vec::new(), before);
    let refused = late.recv_timeout(WAIT).unwrap().unwrap_err();
    assert_eq!(refused, Refusal::Invalid(crate::conductor::REPLACED.into()));
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
    // Prepared for the project that is open now: applied.
    let outcome = handle.submit_expecting(tempo(90.0), Vec::new(), opened);
    outcome.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(handle.view().session.project.tempo.bpm, 90.0);
    // A sender that names no project is not held to one.
    handle
        .submit(tempo(95.0))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
}

#[test]
fn opening_waits_until_the_last_take_is_written() {
    use std::sync::atomic::Ordering;
    let (handle, _ports) = started();
    let rev = handle.view().session.project.rev;
    let (journal, _events) = crossbeam_channel::unbounded();
    let open = || {
        let session = another_session();
        let opened = handle.open_folder(
            rev,
            session,
            Vec::new(),
            Author::User,
            "Open",
            journal.clone(),
            None,
        );
        opened.recv_timeout(WAIT).unwrap()
    };
    let pending = &handle.shared().take_pending;
    pending.store(true, Ordering::Release);
    assert_eq!(open(), Err(crate::conductor::TAKE_PENDING));
    assert_eq!(handle.view().session.project.tracks[0].name, "Bass");
    pending.store(false, Ordering::Release);
    assert_eq!(open(), Ok(rev + 1));
    assert_eq!(handle.view().session.project.tracks[0].name, "Lead");
}

#[test]
fn studio_learn_uses_the_displayed_epoch_and_plugin_slot_when_the_first_cc_arrives() {
    use crate::{
        midi::{
            io::MidiRequest,
            router::{LearnTarget, RouterStatus},
        },
        model::{
            InsertId, ParamTarget, StripRef,
            routing::{Endpoint, Match},
        },
    };
    let (handle, _ports) = started();
    let track = TrackId(0);
    let insert = InsertId(2);
    let instrument = ParamTarget {
        insert: None,
        id: 7,
    };
    let effect = ParamTarget {
        insert: Some(insert),
        id: 7,
    };
    let change = |cmds| {
        handle
            .submit(tx(Author::User, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    change(vec![
        Command::SetInstrument {
            track,
            plugin: Some("clap:original".into()),
        },
        Command::AddInsert {
            strip: StripRef::Track { track },
            plugin: "clap:effect".into(),
            at: None,
        },
    ]);
    let displayed = handle.view();
    let capture = |param| LearnTarget::capture(&displayed.session.project, track, param).unwrap();
    let inbox = handle.shared().take_midi_inbox().unwrap();
    handle.shared().publish_routing(RouterStatus {
        client: Some(1),
        ..RouterStatus::default()
    });
    let old = handle.in_epoch(42);
    old.learn_controller(Some(capture(effect))).unwrap();
    old.learn_controller(None).unwrap();
    assert_eq!(
        inbox.try_recv().unwrap(),
        MidiRequest::Learn {
            epoch: 42,
            target: Some(capture(effect))
        }
    );
    assert_eq!(
        inbox.try_recv().unwrap(),
        MidiRequest::Learn {
            epoch: 42,
            target: None
        }
    );

    let arm = |param| {
        let target = capture(param);
        handle.learn_controller(Some(target.clone())).unwrap();
        let MidiRequest::Learn {
            epoch,
            target: Some(armed),
        } = inbox.try_recv().unwrap()
        else {
            panic!("expected MIDI learn")
        };
        assert_eq!(target, armed);
        (epoch, armed)
    };
    let first_cc = |(epoch, armed)| {
        let from = Endpoint::Port {
            name: "Controller".into(),
        };
        handle.bind_learned(epoch, armed, from, Match::default());
        // A FIFO barrier for the conductor's consumption of the controller message.
        assert_eq!(handle.redo().recv_timeout(WAIT).unwrap(), None);
    };
    let original = arm(instrument);
    let insert_target = arm(effect);
    change(vec![Command::SetInstrument {
        track,
        plugin: Some("clap:replacement".into()),
    }]);
    first_cc(original);
    assert!(
        handle.view().session.project.bindings.is_empty(),
        "a replacement must not receive the old parameter assignment"
    );
    first_cc(insert_target);
    let bound = handle.view();
    assert_eq!(bound.session.project.bindings.len(), 1);
    assert_eq!(
        bound.session.project.bindings[0].target, effect,
        "the instrument replacement leaves the selected insert intact"
    );
    let removed = arm(effect);
    change(vec![Command::RemoveInsert { insert }]);
    let remaining = handle.view().session.project.bindings.len();
    first_cc(removed);
    assert_eq!(
        handle.view().session.project.bindings.len(),
        remaining,
        "the removed insert must not bind the instrument with the same parameter id"
    );
}

fn publish_level(h: &Handle, track: TrackId, plugin: &str) {
    let bank = crate::engine::params::Parameters::new(
        plugin.into(),
        vec![km_ipc::wire::ParamInfo {
            id: 7,
            name: "Level".into(),
            max: 1.0,
            automatable: true,
            ..Default::default()
        }],
    );
    h.shared()
        .publish_controls(std::iter::once((track, bank.into())));
}

#[test]
fn inserting_before_another_new_track_keeps_each_creation_identity_on_replay() {
    use std::sync::Arc;
    let before = Session::default();
    let commands = tx(
        Author::User,
        At::Now,
        vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::InsertTrack {
                name: "Bass".into(),
                before: TrackId(0),
                role: None,
            },
        ],
    );
    let prepared = crate::command::apply_tx(before.clone(), &commands, 0).unwrap();
    assert_eq!(
        prepared.created,
        [Created::Track(TrackId(0)), Created::Track(TrackId(1))]
    );
    let project = &prepared.session.project;
    assert_eq!(project.tracks[0].name, "Bass");
    let mut created: Vec<_> = [TrackId(0), TrackId(1)]
        .map(|id| project.track(id).unwrap().allocation.clone())
        .into();
    let replayed = crate::conductor::replay_onto(
        &before,
        [&before.project, project],
        &prepared.created,
        &commands,
        0,
        &mut created,
    )
    .unwrap();
    for (a, b) in replayed.project.tracks.iter().zip(&project.tracks) {
        assert_eq!(a.id, b.id);
        assert!(Arc::ptr_eq(&a.allocation, &b.allocation));
    }
}

#[test]
fn a_new_bus_keeps_its_gesture_identity_on_both_sides_of_a_pending_bar() {
    let mut session = Session::default();
    session.perf.playing = true;
    let (h, _ports, _) = spawn(session, Box::new(|_| true));
    h.shared().clock.set(true, 3648.0);
    h.submit(tx(
        Author::Api,
        At::NextBar,
        vec![Command::SetTempo { bpm: 115.0 }],
    ))
    .recv_timeout(WAIT)
    .unwrap()
    .unwrap();
    let done = h
        .submit(tx(
            Author::User,
            At::Now,
            vec![Command::AddBus {
                name: "Return".into(),
            }],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let [Created::Bus(id)] = done.created.as_slice() else {
        panic!("expected a bus")
    };
    let view = h.view();
    assert_ne!(
        view.project_at(3648.0).tempo.bpm,
        view.project_at(3840.0).tempo.bpm
    );
    let before = view.project_at(3648.0).bus(*id).unwrap();
    let after = view.project_at(3840.0).bus(*id).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &before.allocation,
        &after.allocation
    ));
}

#[test]
fn guarded_device_edit_preserves_the_other_instrument_until_the_bar() {
    use crate::{
        midi::router::LearnTarget,
        model::{
            Instrument, ModTarget, Modulation, Modulator, ParamTarget, Role, Track,
            routing::{Endpoint, Match},
        },
    };
    let track = TrackId(0);
    let target = ModTarget::Param {
        insert: None,
        id: 7,
    };
    let mut a = Track::new(track, "Lead".into(), Role::Lead);
    a.instrument = Some(Instrument::new("A".into()));
    let mut session = Session::default();
    session.project.next_id = 1;
    session.project.tracks.push(a.into());
    let original = Modulator {
        max: 0.5,
        ..Default::default()
    };
    session.project.modulators.push(Modulation {
        track,
        target,
        modulator: original.clone(),
    });
    session.perf.playing = true;
    let (h, _ports, _) = spawn(session, Box::new(|_| true));
    publish_level(&h, track, "B");
    h.shared().clock.set(true, 3648.0);
    let replacement = Modulator {
        min: 0.25,
        ..Default::default()
    };
    let done = h
        .submit(tx(
            Author::Api,
            At::NextBar,
            vec![
                Command::SetInstrument {
                    track,
                    plugin: Some("B".into()),
                },
                Command::SetModulator {
                    track,
                    target,
                    modulator: Some(replacement.clone()),
                },
            ],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(done.landing_bar, Some(3840));
    let view = h.view();
    assert_eq!(view.project_at(3648.0).modulators[0].modulator, original);
    assert_eq!(view.project_at(3840.0).modulators[0].modulator, replacement);
    let param = ParamTarget {
        insert: None,
        id: 7,
    };
    let armed = LearnTarget::capture(&view.session.project, track, param).unwrap();
    h.bind_learned(
        view.epoch(),
        armed,
        Endpoint::Port {
            name: "Controller".into(),
        },
        Match::default(),
    );
    let edit = tx(
        Author::User,
        At::Now,
        vec![Command::SetModulator {
            track,
            target,
            modulator: None,
        }],
    );
    h.submit_device_edit(view.epoch(), track, None, Some("B".into()), edit)
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    let view = h.view();
    assert_eq!(
        view.project_at(3648.0).modulators,
        vec![Modulation {
            track,
            target,
            modulator: original
        }]
    );
    let after_bar = view.project_at(3840.0);
    assert!(after_bar.modulators.is_empty());
    assert_eq!(after_bar.bindings.len(), 1);
    assert_eq!(after_bar.bindings[0].target, param);
    assert!(
        view.project_at(3648.0).bindings.is_empty(),
        "A must not inherit the controller learned for B"
    );
}

#[test]
fn locks_and_remove_from_a_previous_device_refuse_the_replacement() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let instrument = |plugin: &str| Command::SetInstrument {
        track,
        plugin: Some(plugin.into()),
    };
    let apply = |cmd| {
        h.submit(tx(Author::User, At::Now, vec![cmd]))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    apply(instrument("A"));
    let displayed = h.view();
    let owner = displayed
        .session
        .project
        .track(track)
        .unwrap()
        .parameter_plugin(None);
    apply(instrument("B"));
    publish_level(&h, track, "B");
    let lock = LockTarget::Param { track, id: 7 };
    for locked in [false, true] {
        if locked {
            apply(Command::Lock { target: lock });
        }
        let current = h.view();
        for cmd in [
            if locked {
                Command::Unlock { target: lock }
            } else {
                Command::Lock { target: lock }
            },
            Command::SetInstrument {
                track,
                plugin: None,
            },
        ] {
            let tx = tx(Author::User, At::Now, vec![cmd]);
            let result = h
                .submit_device_edit(displayed.epoch(), track, None, owner.map(str::to_owned), tx)
                .recv_timeout(WAIT)
                .unwrap();
            assert!(
                matches!(result,Err(Refusal::Invalid(reason)) if reason.contains("device owning"))
            );
        }
        assert_eq!(h.view().session.project, current.session.project);
    }
}

#[test]
fn instrument_instance_follows_undo_and_redo_across_a_fresh_install() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let plugin = "clap:sine";
    let install = || Command::SetInstrument {
        track,
        plugin: Some(plugin.into()),
    };
    let apply = |cmds| {
        h.submit(tx(Author::User, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    let instrument = || {
        h.view()
            .session
            .project
            .track(track)
            .unwrap()
            .instrument
            .clone()
            .unwrap()
    };

    apply(vec![install()]);
    let first = instrument();
    apply(vec![install()]);
    assert_eq!(instrument().instance(), first.instance());
    publish_level(&h, track, plugin);
    apply(vec![Command::SetParam {
        track,
        plugin: plugin.into(),
        id: 7,
        value: 0.25,
    }]);
    let edited = instrument();
    assert_eq!(edited.instance(), first.instance());
    let saved = serde_json::to_value(&edited).unwrap();
    assert_eq!(
        saved,
        serde_json::json!({"plugin": plugin, "params": {"7": 0.25}})
    );
    let decoded: crate::model::Instrument = serde_json::from_value(saved).unwrap();
    assert_eq!(decoded, edited);
    assert_ne!(decoded.instance(), edited.instance());

    apply(vec![
        Command::SetInstrument {
            track,
            plugin: None,
        },
        install(),
    ]);
    let fresh = instrument();
    assert_eq!(fresh, first);
    assert_ne!(fresh.instance(), first.instance());
    assert!(h.undo().recv_timeout(WAIT).unwrap().is_some());
    assert_eq!(instrument(), edited);
    assert_eq!(instrument().instance(), first.instance());
    assert!(h.redo().recv_timeout(WAIT).unwrap().is_some());
    assert_eq!(instrument(), fresh);
    assert_eq!(instrument().instance(), fresh.instance());
}

#[test]
fn instrument_instance_across_a_pending_bar_tracks_the_install_that_created_it() {
    let (h, _ports) = started();
    let track = TrackId(0);
    let assign = |plugin: Option<&str>| Command::SetInstrument {
        track,
        plugin: plugin.map(str::to_owned),
    };
    let apply = |at, cmds| {
        h.submit(tx(Author::User, at, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    let instances = || {
        let view = h.view();
        [3648.0, 3840.0].map(|tick| {
            view.project_at(tick)
                .track(track)
                .unwrap()
                .instrument
                .as_ref()
                .unwrap()
                .instance()
        })
    };

    apply(At::Now, vec![Command::Play]);
    h.shared().clock.set(true, 3648.0);
    apply(At::NextBar, vec![Command::SetTempo { bpm: 115.0 }]);
    apply(At::Now, vec![assign(Some("clap:sine"))]);
    let [before, after] = instances();
    assert_eq!(before, after, "one immediate install owns both snapshots");

    apply(At::NextBar, vec![assign(None), assign(Some("clap:sine"))]);
    let [live, queued] = instances();
    assert_eq!(live, before);
    assert_ne!(queued, live);
    apply(At::Now, vec![assign(Some("clap:sine"))]);
    assert_eq!(
        instances(),
        [live, queued],
        "a same-key edit keeps each owner"
    );
}

#[test]
fn timeline_count_starts_at_the_cursor_and_punch_out_keeps_transport_running() {
    use crate::model::{LoopRegion, TimelineRecord};
    let (handle, mut ports) = started();
    handle.shared().metronome.set_count_bars(1);
    handle
        .submit(tx(
            Author::User,
            At::Now,
            vec![
                Command::ArmTrack {
                    track: TrackId(0),
                    armed: true,
                },
                Command::SetLoopRegion {
                    region: Some(LoopRegion {
                        start: 400,
                        end: 800,
                    }),
                },
                Command::SetLoopEnabled { enabled: false },
                Command::RecordTimeline {
                    start: Some(TimelineRecord {
                        cursor: 250,
                        punch_in: true,
                        punch_out: true,
                    }),
                },
            ],
        ))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    // Play is flushed at the end of the conductor pass, after the receipt.
    handle.set_closing(false).recv_timeout(WAIT).unwrap();
    let mut counted = None;
    while let Ok(msg) = ports.from_conductor.pop() {
        if let ClockMsg::Play {
            from_tick,
            count_in: Some(_),
        } = msg
        {
            counted = Some(from_tick);
        }
    }
    assert_eq!(counted, Some(250.));
    assert!(handle.view().session.perf.recording());
    render_ahead_of_recording(&handle, 800.);
    wait_for_view(&handle, |v| v.session.perf.timeline_pass.is_none());
    assert!(handle.view().session.perf.playing);
}

#[test]
fn an_automation_gesture_uses_the_musicians_clock_and_keeps_intervening_edits() {
    use crate::model::{AutomationMode, LanePoint, LaneTarget};
    let (h, _ports) = started();
    let track = TrackId(0);
    let send = |author, cmds| {
        h.submit(tx(author, At::Now, cmds))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    send(
        Author::User,
        vec![
            Command::SetTimelineAutomation {
                track,
                target: LaneTarget::Volume,
                mode: Some(AutomationMode::Latch),
                enabled: None,
                points: Some(vec![LanePoint {
                    tick: 0,
                    value: 1.,
                    curve: 0.,
                }]),
            },
            Command::ArmAutomation {
                armed: true,
                punch_in: false,
                punch_out: false,
            },
            Command::PlayTimeline,
        ],
    );
    let now = |tick| {
        let c = &h.shared().clock;
        c.set(true, tick + 80.);
        c.set_anchor(crate::conductor::Anchor {
            at: std::time::Instant::now(),
            tick,
            rate: 0.001,
            end: None,
        });
    };
    now(120.25);
    send(
        Author::User,
        vec![Command::TouchAutomation {
            track,
            target: LaneTarget::Volume,
            value: Some(1.7),
        }],
    );
    let other = send(
        Author::Mcp,
        vec![Command::AddTrack {
            name: "Other".into(),
            role: None,
        }],
    );
    now(240.25);
    let pass = send(Author::User, vec![Command::Stop]);
    assert_eq!(pass.rev, other.rev + 1);
    let view = h.view();
    let recorded = &view.session.project.tracks[0].automation_lanes[0];
    assert_eq!(recorded.value_at(119.), Some(1.));
    assert_eq!(recorded.value_at(120.), Some(1.7));
    assert_eq!(recorded.value_at(239.), Some(1.7));
    assert_eq!(recorded.value_at(240.), Some(1.));
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    let restored = h.view();
    assert_eq!(restored.session.project.tracks[1].name, "Other");
    assert_eq!(
        restored.session.project.tracks[0].automation_lanes[0]
            .points
            .len(),
        1
    );
}
