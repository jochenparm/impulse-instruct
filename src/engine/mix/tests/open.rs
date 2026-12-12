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

    // The second rebuild includes a parameter rescan on the same live helper.
    let mut rebuild = |instrument: &mut Running| {
        let (chain, fd) = Chain::create().unwrap();
        helper.activate(48_000, 128, 0, None, fd.as_fd()).unwrap();
        instrument.chain = Arc::new(chain);
        instrument.status = Default::default();
        let mut rebuilt = plan(instrument, 2);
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

#[test]
fn a_skipped_block_keeps_the_reset_ahead_of_a_full_instrument_block() {
    use km_ipc::shm::MAX_EVENTS;
    use km_ipc::wire::ParamInfo;

    let (chain, _fd) = Chain::create().unwrap();
    let track = TrackId(0);
    let knob = ParamInfo {
        id: 1,
        min: 0.0,
        max: 1.0,
        ..Default::default()
    };
    let parameters = Arc::new(Parameters::new("source".into(), vec![knob]));
    assert!(parameters.preview(1, 0.75));
    let plan = ChainPlan {
        chain: Arc::new(chain),
        stages: vec![Stage {
            helper_instance: 1,
            slot: 0,
            insert: None,
            parameters,
        }],
        status: Default::default(),
    };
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
    assert!(!plan.start(Some(track), None, &cycle, &mut scratch));
    cycle.deadline = Instant::now() + Duration::from_secs(2);
    assert!(plan.start(Some(track), None, &cycle, &mut scratch));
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
    assert!(plan.start(Some(track), None, &cycle, &mut scratch));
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
    assert!(plan.start(Some(track), None, &cycle, &mut scratch));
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
