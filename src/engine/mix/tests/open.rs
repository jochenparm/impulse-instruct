use super::*;

fn open_with_same_instrument(plan_first: bool) {
    let Some((_helper, session, instrument)) = loaded_keys() else {
        return;
    };
    let track = TrackId(0);
    let (handle, clock, _) = crate::conductor::spawn(session.clone(), Box::new(|_| true));
    let old = handle.view().epoch();
    let mut live = handle.shared().take_live_in().unwrap();
    let (mut supervisor, plans) = plan_rings();
    let mut publish = |epoch| {
        let mut plan = mix_plan(
            &session.project,
            std::slice::from_ref(&instrument),
            &Default::default(),
            &Default::default(),
        );
        plan.epoch = epoch;
        assert!(supervisor.plans.push(Box::new(plan)).is_ok());
    };
    let (midi, mut output) = rtrb::RingBuffer::new(16);
    let timeout = Duration::from_secs(5);
    let mut engine = Engine::new(48_000., clock, handle.shared().clone(), plans, midi)
        .with_timeout(timeout)
        .with_parallel_chains(plan_first);
    let press = |pitch| EventKind::NoteOn { pitch, vel: 100 };
    let up = |pitch| EventKind::NoteOff { pitch };
    publish(old);
    assert!(queue_live(&mut live, old, track, press(69)));
    assert!(render(&mut engine) > 0.1);
    assert_eq!(output.pop().unwrap().kind, press(69));

    let new = handle
        .open(session.clone(), Vec::new(), Author::Api, "Open replacement")
        .recv_timeout(timeout)
        .unwrap();
    assert!(queue_live(&mut live, new, track, press(72)));
    if plan_first {
        // Hold the snapshot back for a block while the same chain changes owner.
        let (mut full, mut reader) = rtrb::RingBuffer::new(1);
        assert!(full.push(engine.cur.clone().unwrap()).is_ok());
        engine.clock.retire = full;
        publish(new);
        assert_eq!(render(&mut engine), 0.0, "the source key is still sounding");
        assert_eq!(engine.cur.as_ref().unwrap().epoch, old);
        assert!(reader.pop().is_ok());
    } else {
        assert!(render(&mut engine) > 0.1);
        assert_eq!(engine.cur.as_ref().unwrap().epoch, new);
        assert_eq!(engine.plan.epoch, old);
        publish(new);
    }
    assert!(
        render(&mut engine) > 0.1,
        "the held destination key must start"
    );
    assert_eq!(output.pop().unwrap().kind, press(72));
    // A late source key-up and a same-project plan must leave the new key alone.
    publish(new);
    assert!(queue_live(&mut live, old, track, up(69)));
    assert!(render(&mut engine) > 0.1);
    assert!(queue_live(&mut live, new, track, up(72)));
    assert_eq!(render(&mut engine), 0.0, "no source voice may survive Open");
    assert_eq!(output.pop().unwrap().kind, up(69));
    assert_eq!(output.pop().unwrap().kind, up(72));
    assert!(output.pop().is_err());
}

#[test]
fn a_retained_instrument_stops_the_old_key_when_the_plan_arrives_first() {
    open_with_same_instrument(true);
}

#[test]
fn a_retained_instrument_starts_the_held_key_after_a_snapshot_first_open() {
    open_with_same_instrument(false);
}

#[test]
fn rebuilding_before_the_first_block_preserves_one_pending_instrument_reset() {
    use std::os::fd::AsFd;

    let Some((mut helper, session, mut instrument)) = loaded_keys() else {
        return;
    };
    let plan = |running: &Running, epoch| {
        let mut plan = mix_plan(
            &session.project,
            std::slice::from_ref(running),
            &Default::default(),
            &Default::default(),
        );
        plan.epoch = epoch;
        plan
    };
    let mut before = plan(&instrument, 1);
    let mut opened = plan(&instrument, 2);
    opened.adopt(&mut before);

    let (_other_helper, _, replacement) = loaded_keys().unwrap();
    let mut other = plan(&replacement, 2);
    other.adopt(&mut opened);
    assert!(!replacement.status.reset_notes.load(Ordering::Relaxed));

    // Cold Undo can recreate the track while retaining the same live instrument.
    // The second rebuild rescans that restored track's parameters.
    let restored = Arc::new(());
    let mut rebuild = |instrument: &mut Running| {
        let (chain, fd) = Chain::create().unwrap();
        helper.activate(48_000, 128, 0, None, fd.as_fd()).unwrap();
        instrument.chain = Arc::new(chain);
        instrument.status = Default::default();
        let mut rebuilt = plan(instrument, 2);
        rebuilt.strips[0].owner = restored.clone();
        rebuilt.adopt(&mut opened);
        opened = rebuilt;
    };
    rebuild(&mut instrument);
    assert!(instrument.status.reset_notes.load(Ordering::Relaxed));
    instrument.stages[0].parameters = Arc::new(Parameters::new(String::new(), vec![]));
    rebuild(&mut instrument);
    assert!(instrument.status.reset_notes.swap(false, Ordering::Relaxed));
    rebuild(&mut instrument);
    assert!(!instrument.status.reset_notes.load(Ordering::Relaxed));
}

fn instrument_with_knob() -> ChainPlan {
    use km_ipc::wire::ParamInfo;

    let (chain, _fd) = Chain::create().unwrap();
    let knob = ParamInfo {
        id: 1,
        min: 0.0,
        max: 1.0,
        ..Default::default()
    };
    let parameters = Arc::new(Parameters::new("source".into(), vec![knob]));
    ChainPlan {
        hold: None,
        chain: Arc::new(chain),
        stages: vec![Stage {
            before: 0,
            controls: Default::default(),
            key: None,
            helper_instance: 1,
            slot: 0,
            insert: None,
            parameters,
        }],
        status: Default::default(),
    }
}

#[test]
fn a_skipped_block_keeps_the_reset_ahead_of_a_full_instrument_block() {
    use km_ipc::shm::MAX_EVENTS;

    let mut plan = instrument_with_knob();
    let track = TrackId(0);
    assert!(plan.stages[0].parameters.preview(1, 0.75));
    plan.status.reset_notes.store(true, Ordering::Relaxed);
    let mut scratch = Vec::with_capacity(MAX_EVENTS);
    let mut input = vec![
        OutEvent {
            track,
            frame: 0,
            kind: EventKind::NoteOn {
                pitch: 72,
                vel: 100
            }
        };
        crate::engine::EVENTS - 1
    ];
    let last = input.last_mut().unwrap();
    last.frame = 63;
    last.kind = EventKind::NoteOff { pitch: 72 };
    let mut cycle = Cycle {
        number: 1,
        transport: Transport {
            frames: 64,
            ..Default::default()
        },
        deadline: Instant::now(),
        frames: 64,
        events: &input,
    };
    assert!(!plan.start(Some(track), None, &cycle, &[], &mut scratch));
    cycle.deadline = Instant::now() + Duration::from_secs(2);
    assert!(plan.start(Some(track), None, &cycle, &[], &mut scratch));
    assert_eq!(scratch.capacity(), MAX_EVENTS);
    assert_eq!(
        wait_go(&plan.chain, 0, 0, Duration::ZERO, Some(cycle.deadline)),
        Some(1)
    );
    // SAFETY: this test is the sole helper, between wait_go and stage_done.
    let events = unsafe { block(&plan.chain, 0) }.events;
    let (reset, destination) = events.split_at(6 + 128);
    for (event, cc) in reset.iter().zip([123, 64, 66, 67, 69]) {
        assert_eq!(
            (event.offset, event.kind, event.key, event.value),
            (0, EV_CC, cc, 0.0)
        );
    }
    let bend = reset[5];
    assert_eq!(
        (bend.offset, bend.kind, bend.value),
        (0, EV_PITCH_BEND, 0.0)
    );
    for (pitch, event) in reset[6..].iter().enumerate() {
        assert_eq!(
            (event.offset, event.kind, event.key),
            (0, EV_NOTE_OFF, pitch as u8)
        );
    }
    assert_eq!(events.len(), MAX_EVENTS);
    assert_eq!(destination[0].kind, EV_NOTE_ON);
    let last = destination.last().unwrap();
    assert_eq!((last.offset, last.kind, last.key), (63, EV_NOTE_OFF, 72));
    stage_done(&plan.chain, 0, 1);

    // The full adoption block deferred the knob. The next block has all its
    // ordinary slots, with the knob before the attacks and the release last.
    cycle.number = 2;
    assert!(plan.start(Some(track), None, &cycle, &[], &mut scratch));
    assert_eq!(
        wait_go(&plan.chain, 0, 1, Duration::ZERO, Some(cycle.deadline)),
        Some(2)
    );
    // SAFETY: this test is the sole helper, between wait_go and stage_done.
    let events = unsafe { block(&plan.chain, 0) }.events;
    assert_eq!(events.len(), crate::engine::EVENTS);
    assert_eq!((events[0].kind, events[0].value), (EV_PARAM, 0.75));
    assert_eq!(events[1].kind, EV_NOTE_ON);
    assert_eq!(events.last().unwrap().kind, EV_NOTE_OFF);
    stage_done(&plan.chain, 0, 2);

    // An earlier flood of automation must not displace a later key or its release.
    let mut automated = input.clone();
    for event in &mut automated[..MAX_EVENTS - 3] {
        event.kind = EventKind::Param {
            insert: None,
            id: 1,
            value: 0.25,
        };
    }
    cycle.events = &automated;
    cycle.number = 3;
    plan.status.reset_notes.store(true, Ordering::Relaxed);
    assert!(plan.start(Some(track), None, &cycle, &[], &mut scratch));
    assert_eq!(
        wait_go(&plan.chain, 0, 2, Duration::ZERO, Some(cycle.deadline)),
        Some(3)
    );
    // SAFETY: this test is the sole helper, between wait_go and stage_done.
    let events = unsafe { block(&plan.chain, 0) }.events;
    assert_eq!(events.len(), MAX_EVENTS);
    assert_eq!(events[MAX_EVENTS - 2].kind, EV_NOTE_ON);
    assert_eq!(events[MAX_EVENTS - 1].kind, EV_NOTE_OFF);
    stage_done(&plan.chain, 0, 3);
}

#[test]
fn a_full_midi_effect_input_leaves_the_instruments_own_automation_budget_intact() {
    use km_ipc::handover::forward_midi;
    use km_ipc::shm::MAX_EVENTS;

    let track = TrackId(0);
    let mut plan = instrument_with_knob();
    plan.stages.insert(
        0,
        Stage {
            before: 0,
            controls: Default::default(),
            key: None,
            helper_instance: 2,
            slot: 1,
            insert: Some(crate::model::InsertId(3)),
            parameters: Arc::new(Parameters::new("octave".into(), vec![])),
        },
    );
    plan.status.reset_notes.store(true, Ordering::Relaxed);
    let mut scratch = Vec::with_capacity(MAX_EVENTS);
    let count = MAX_EVENTS - (6 + 128);
    let mut input: Vec<_> = (0..count)
        .map(|i| {
            let frame = (i / 16) as u32;
            let pitch = 32 + (i % 16) as u8;
            let kind = if frame.is_multiple_of(2) {
                EventKind::NoteOn { pitch, vel: 100 }
            } else {
                EventKind::NoteOff { pitch }
            };
            OutEvent { track, frame, kind }
        })
        .collect();
    input.push(OutEvent {
        track,
        frame: 60,
        kind: EventKind::Param {
            insert: None,
            id: 1,
            value: 0.25,
        },
    });
    let cycle = Cycle {
        number: 1,
        transport: Transport {
            frames: 64,
            ..Default::default()
        },
        deadline: Instant::now() + Duration::from_secs(2),
        frames: 64,
        events: &input,
    };
    assert!(plan.start(Some(track), None, &cycle, &[], &mut scratch));
    assert_eq!(
        wait_go(&plan.chain, 1, 0, Duration::ZERO, Some(cycle.deadline)),
        Some(1)
    );
    // SAFETY: stage 1 owns this input and its sleeping successor until stage_done.
    unsafe {
        let events = block(&plan.chain, 1).events;
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(forward_midi(&plan.chain, 1, &events[6 + 128..]), count);
    }
    stage_done(&plan.chain, 1, 1);
    for stage in &plan.chain.stages[..2] {
        assert_eq!(stage.reset_notes.load(Ordering::Relaxed), 1);
    }
    assert_eq!(
        wait_go(&plan.chain, 0, 0, Duration::ZERO, Some(cycle.deadline)),
        Some(1)
    );
    // SAFETY: stage 0 is now running, and has not signalled completion.
    let events = unsafe { block(&plan.chain, 0) }.events;
    let knob = events.last().unwrap();
    assert_eq!(
        (knob.offset, knob.kind, knob.id, knob.value),
        (60, EV_PARAM, 1, 0.25)
    );
    assert_eq!(events.len(), MAX_EVENTS + 1);
    stage_done(&plan.chain, 0, 1);
}
