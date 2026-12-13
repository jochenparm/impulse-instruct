use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use km_ipc::handover::{
    block, chain_idle, finish_cycle, forward_midi, stage_done, start_cycle, wait_go, write_events,
    write_transport,
};
use km_ipc::shm::{Chain, EV_NOTE_ON, EV_PARAM, Event, MAX_EVENTS, TAIL, Transport};
use km_ipc::wire::{Message, Notice, Reply, Request, read_frame, recv_fd, send_fd, write_frame};

const NO_SPIN: Duration = Duration::ZERO;

/// A stage that adds `add` to every input sample plus the number of events
/// it was handed, so the test can see both audio and events arrive.
fn spawn_stage(chain: Arc<Chain>, stage: usize, add: f32, quit: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut last = 0;
        while !quit.load(Ordering::Relaxed) {
            let deadline = Instant::now() + Duration::from_millis(50);
            let Some(cycle) = wait_go(&chain, stage, last, NO_SPIN, Some(deadline)) else {
                continue;
            };
            // SAFETY: this thread is the stage, between wait_go and stage_done.
            let b = unsafe { block(&chain, stage) };
            let bonus = b.events.len() as f32;
            for ch in 0..2 {
                for (out, input) in b.output[ch].iter_mut().zip(b.input[ch]) {
                    *out = input + add + bonus;
                }
            }
            stage_done(&chain, stage, cycle);
            last = cycle;
        }
    });
}

#[test]
fn frames_round_trip_with_blob() {
    let message = Message::Request {
        seq: 7,
        params_after_load: false,
        body: Request::Activate {
            sample_rate: 48_000,
            max_frames: 256,
            stage: 2,
            cpu: Some(3),
        },
    };
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &message, b"state bytes").unwrap();
    write_frame(
        &mut bytes,
        &Message::Notice {
            body: Notice::StateDirty,
        },
        &[],
    )
    .unwrap();
    let mut reader = bytes.as_slice();
    assert_eq!(
        read_frame(&mut reader).unwrap(),
        (message, b"state bytes".to_vec())
    );
    let (second, blob) = read_frame(&mut reader).unwrap();
    assert_eq!(
        second,
        Message::Notice {
            body: Notice::StateDirty
        }
    );
    assert!(blob.is_empty());
    assert!(
        read_frame(&mut reader).is_err(),
        "end of stream is an error, not a frame"
    );
}

#[test]
fn open_editor_frames_default_missing_restored_to_false() {
    let request = |restored| Message::Request {
        seq: 7,
        params_after_load: false,
        body: Request::OpenEditor {
            title: "Synth".into(),
            restored,
        },
    };
    let legacy = br#"{"kind":"request","seq":7,"body":{"req":"open_editor","title":"Synth"}}"#;
    let mut frame = Vec::new();
    frame.extend_from_slice(&(legacy.len() as u32).to_le_bytes());
    frame.extend_from_slice(&0u32.to_le_bytes());
    frame.extend_from_slice(legacy);
    assert_eq!(read_frame(&mut frame.as_slice()).unwrap().0, request(false));

    for restored in [false, true] {
        let message = request(restored);
        frame.clear();
        write_frame(&mut frame, &message, &[]).unwrap();
        assert_eq!(read_frame(&mut frame.as_slice()).unwrap().0, message);
    }
}

#[test]
fn legacy_load_frames_omit_the_parameter_snapshot_flag() {
    let legacy = serde_json::json!({"kind":"request","seq":7,"body":{"req":"set_state"}});
    let request = |params_after_load| Message::Request {
        seq: 7,
        body: Request::SetState,
        params_after_load,
    };
    assert_eq!(
        serde_json::from_value::<Message>(legacy.clone()).unwrap(),
        request(false)
    );
    assert_eq!(serde_json::to_value(request(false)).unwrap(), legacy);
    let mut opted_in = legacy;
    opted_in["params_after_load"] = true.into();
    assert_eq!(serde_json::to_value(request(true)).unwrap(), opted_in);
}

#[test]
fn oversized_frame_header_is_refused_before_allocating() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    assert!(read_frame(&mut bytes.as_slice()).is_err());
}

#[test]
fn chain_fd_crosses_a_socket_and_maps_the_same_memory() {
    let (chain, fd) = Chain::create().unwrap();
    let (a, b) = UnixStream::pair().unwrap();
    // A frame first: the descriptor must not be swallowed by reading it.
    let reply = Message::Reply {
        seq: 1,
        body: Reply::Pong,
    };
    write_frame(&mut &a, &reply, &[]).unwrap();
    send_fd(a.as_fd(), fd.as_fd()).unwrap();
    assert_eq!(read_frame(&mut &b).unwrap().0, reply);
    let other = Chain::open(recv_fd(b.as_fd()).unwrap()).unwrap();
    chain.stages[3].io.store(1, Ordering::Relaxed);
    assert_eq!(other.stages[3].io.load(Ordering::Relaxed), 1);
    assert_eq!(other.stages[0].next.load(Ordering::Relaxed), TAIL);
}

#[test]
fn a_file_that_is_not_a_chain_is_refused() {
    let fd = rustix::fs::memfd_create("not-a-chain", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&fd, 4096).unwrap();
    assert!(Chain::open(&fd).is_err());
}

#[test]
fn resuming_a_cycle_waits_for_the_insert_and_never_restarts_a_busy_chain() {
    use km_ipc::handover::resume_cycle;
    let (chain, _fd) = Chain::create().unwrap();
    chain.stages[0].next.store(TAIL, Ordering::Relaxed);
    chain.stages[1].next.store(TAIL, Ordering::Relaxed);
    assert!(!resume_cycle(&chain, 0, 1));
    for cycle in 1..=4 {
        start_cycle(&chain, cycle, 0);
        assert!(!resume_cycle(&chain, cycle, 1));
        stage_done(&chain, 0, cycle);
        assert!(chain_idle(&chain, cycle));
        assert!(resume_cycle(&chain, cycle, 1));
        assert_eq!(chain.stages[1].go.load(Ordering::Acquire), cycle);
        assert!(!finish_cycle(&chain, cycle, NO_SPIN, Some(Instant::now())));
        assert!(!resume_cycle(&chain, cycle, 1));
        stage_done(&chain, 1, cycle);
        assert!(chain_idle(&chain, cycle));
        assert!(!resume_cycle(&chain, cycle, 1));
        assert!(chain_idle(&chain, cycle));
    }
}

#[test]
fn two_stages_run_in_order_inside_one_cycle() {
    let (chain, _fd) = Chain::create().unwrap();
    let chain = Arc::new(chain);
    let quit = Arc::new(AtomicBool::new(false));
    // Stage 0 reads buffer 0 and writes 1; stage 1 reads 1 and writes 0.
    chain.stages[0].io.store(0, Ordering::Relaxed);
    chain.stages[0].next.store(1, Ordering::Relaxed);
    chain.stages[1].io.store(1, Ordering::Relaxed);
    chain.stages[1].next.store(TAIL, Ordering::Relaxed);
    spawn_stage(chain.clone(), 0, 1.0, quit.clone());
    spawn_stage(chain.clone(), 1, 10.0, quit.clone());

    let note = Event {
        offset: 5,
        kind: EV_NOTE_ON,
        key: 60,
        value: 0.8,
        ..Event::default()
    };
    for cycle in 1..=200u32 {
        // SAFETY: the chain is idle (previous cycle finished below).
        unsafe {
            write_transport(
                &chain,
                Transport {
                    frames: 64,
                    ..Transport::default()
                },
            );
            write_events(&chain, 0, &[note]);
            write_events(&chain, 1, &[]);
            (&mut (*chain.buffer_ptr(0)))[0][..64].fill(cycle as f32);
        }
        start_cycle(&chain, cycle, 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        assert!(
            finish_cycle(&chain, cycle, NO_SPIN, Some(deadline)),
            "cycle {cycle}"
        );
        assert!(chain_idle(&chain, cycle));
        // SAFETY: idle again.  Input + 1 (stage 0) + 1 event + 10 (stage 1).
        let out = unsafe { (&(*chain.buffer_ptr(0)))[0][..64].to_vec() };
        assert!(
            out.iter().all(|&v| v == cycle as f32 + 12.0),
            "cycle {cycle}: {}",
            out[0]
        );
        let (s0, s1) = (&chain.stages[0], &chain.stages[1]);
        assert!(s0.done_ns.load(Ordering::Relaxed) <= s1.woken_ns.load(Ordering::Relaxed));
    }
    quit.store(true, Ordering::Relaxed);
}

#[test]
fn midi_output_and_full_destination_automation_arrive_in_the_same_cycle() {
    let (chain, _fd) = Chain::create().unwrap();
    chain.stages[0].midi_effect.store(1, Ordering::Relaxed);
    chain.stages[0].next.store(1, Ordering::Relaxed);
    chain.stages[1].io.store(1, Ordering::Relaxed);
    chain.stages[1].next.store(TAIL, Ordering::Relaxed);
    let controls: Vec<_> = (0..MAX_EVENTS)
        .map(|i| Event {
            offset: (i / 2) as u32,
            kind: EV_PARAM,
            id: i as u32,
            ..Event::default()
        })
        .collect();
    let notes: Vec<_> = (0..=MAX_EVENTS)
        .map(|i| Event {
            offset: (i / 2) as u32,
            kind: EV_NOTE_ON,
            key: (i % 128) as u8,
            ..Event::default()
        })
        .collect();
    for (cycle, emitted) in [(1, &notes[..]), (2, &[][..])] {
        // SAFETY: only this thread acts as the app and the two stages in turn.
        unsafe {
            write_transport(
                &chain,
                Transport {
                    frames: MAX_EVENTS as u32,
                    ..Transport::default()
                },
            );
            write_events(&chain, 1, &controls);
            start_cycle(&chain, cycle, 0);
            let deadline = Some(Instant::now() + Duration::from_secs(1));
            assert_eq!(
                wait_go(&chain, 0, cycle - 1, NO_SPIN, deadline),
                Some(cycle)
            );
            let sent = emitted.len().min(MAX_EVENTS);
            assert_eq!(forward_midi(&chain, 0, emitted), sent);
            stage_done(&chain, 0, cycle);
            assert_eq!(
                wait_go(&chain, 1, cycle - 1, NO_SPIN, deadline),
                Some(cycle)
            );
            let mut expected = controls.clone();
            expected.extend_from_slice(&emitted[..sent]);
            expected.sort_by_key(|e| e.offset);
            assert_eq!(block(&chain, 1).events, expected);
            stage_done(&chain, 1, cycle);
            assert!(finish_cycle(&chain, cycle, NO_SPIN, deadline));
        }
    }
}

#[test]
fn midi_output_needs_an_effect_and_a_distinct_successor() {
    let (chain, _fd) = Chain::create().unwrap();
    for (enabled, next) in [(0, 1), (1, 0), (1, TAIL), (1, u32::MAX - 1)] {
        chain.stages[0]
            .midi_effect
            .store(enabled, Ordering::Relaxed);
        chain.stages[0].next.store(next, Ordering::Relaxed);
        // SAFETY: the test owns the entire chain.
        assert_eq!(unsafe { forward_midi(&chain, 0, &[Event::default()]) }, 0);
        assert!(
            chain
                .stages
                .iter()
                .all(|stage| stage.n_in.load(Ordering::Relaxed) == 0)
        );
    }
}

#[test]
fn a_chain_nobody_serves_misses_its_deadline_and_stays_busy() {
    let (chain, _fd) = Chain::create().unwrap();
    let started = Instant::now();
    start_cycle(&chain, 1, 0);
    let deadline = started + Duration::from_millis(20);
    assert!(!finish_cycle(&chain, 1, NO_SPIN, Some(deadline)));
    assert!(started.elapsed() >= Duration::from_millis(20));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(!chain_idle(&chain, 1));
    // The late stage finishing afterwards makes the chain usable again.
    stage_done(&chain, 0, 1);
    assert!(chain_idle(&chain, 1));
}

#[test]
fn too_many_events_are_dropped_not_written_out_of_bounds() {
    let (chain, _fd) = Chain::create().unwrap();
    let many = vec![Event::default(); MAX_EVENTS + 50];
    // SAFETY: nothing is running on this chain.
    assert_eq!(unsafe { write_events(&chain, 0, &many) }, MAX_EVENTS);
    assert_eq!(
        chain.stages[0].n_in.load(Ordering::Relaxed) as usize,
        MAX_EVENTS
    );
}

#[test]
fn each_stage_receives_its_own_stereo_key_for_exactly_the_current_frames() {
    let (chain, fd) = Chain::create().unwrap();
    let helper = Chain::open(fd).unwrap();
    chain.stages[0].next.store(1, Ordering::Relaxed);
    for (cycle, frames) in [(1, 257), (2, 1)] {
        // SAFETY: the previous cycle has completed. Only the app writes now.
        unsafe {
            write_transport(
                &chain,
                Transport {
                    frames,
                    ..Transport::default()
                },
            );
            for (stage, value) in [(0, 0.125), (1, -0.75)] {
                let key = &mut *chain.stages[stage].key_ptr();
                key[0][..frames as usize].fill(value);
                key[1][..frames as usize].fill(-value);
            }
        }
        start_cycle(&chain, cycle, 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        for (stage, value) in [(0, 0.125), (1, -0.75)] {
            assert_eq!(
                wait_go(&helper, stage, cycle - 1, NO_SPIN, Some(deadline)),
                Some(cycle)
            );
            // SAFETY: act as the current helper between wait_go and stage_done.
            let b = unsafe { block(&helper, stage) };
            assert_eq!(b.key[0], vec![value; frames as usize]);
            assert_eq!(b.key[1], vec![-value; frames as usize]);
            assert!(b.input.iter().all(|side| side.iter().all(|v| *v == 0.)));
            stage_done(&helper, stage, cycle);
        }
        assert!(finish_cycle(&chain, cycle, NO_SPIN, Some(deadline)));
    }
}
