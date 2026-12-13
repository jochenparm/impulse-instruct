use super::*;
use crate::{
    command::Session,
    conductor::{self, ClockMsg},
    engine::{Engine, listen::ListenRing, plan_rings},
    model::{LoopRegion, MeterChange, SongTransport, TempoChange},
    sequencer::render::compile_playback,
};
use std::sync::Arc;

const RATE: u32 = 8000;

fn engine(session: &Session) -> (Engine, rtrb::Producer<ClockMsg>) {
    let (handle, mut clock, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
    let (commands, inbox) = rtrb::RingBuffer::new(8);
    clock.from_conductor = inbox;
    let mut engine = Engine::new(
        f64::from(RATE),
        clock,
        handle.shared().clone(),
        plan_rings().1,
        rtrb::RingBuffer::new(8).0,
    );
    engine.cur = Some(Box::new(compile_playback(
        &session.project,
        &session.perf,
        None,
    )));
    (engine, commands)
}

fn play(engine: &mut Engine, commands: &mut rtrb::Producer<ClockMsg>, bars: u8) {
    let controls = &engine.shared.metronome;
    controls.set_count_bars(bars);
    let count_in = controls.request(true);
    assert!(
        commands
            .push(ClockMsg::Play {
                from_tick: 0.,
                count_in
            })
            .is_ok()
    );
}

fn render(engine: &mut Engine, frames: usize) -> Vec<f32> {
    let mut out = vec![0.; frames * 3];
    engine.process(&mut out, 3, Duration::ZERO);
    out.as_chunks::<3>()
        .0
        .iter()
        .map(|sample| {
            assert_eq!(sample[0], sample[1]);
            assert_eq!(sample[2], 0.);
            sample[0]
        })
        .collect()
}

fn starts(out: &[f32]) -> Vec<usize> {
    (0..out.len())
        .filter(|&i| out[i] != 0. && out[i.saturating_sub(32)..i].iter().all(|&s| s == 0.))
        .collect()
}

#[test]
fn the_monitor_click_follows_plugin_delay_and_stays_out_of_listening_and_offline_output() {
    let (mut output, mut commands) = engine(&Session::default());
    let listen = Arc::new(ListenRing::new(RATE));
    output.plan.master.listen = Some(listen.clone());
    output.plan.latency = 19;
    output.shared.metronome.enabled.store(true, Relaxed);
    play(&mut output, &mut commands, 0);
    assert!(render(&mut output, 512).iter().all(|&x| x == 0.));
    let mut output = output.with_metronome();
    play(&mut output, &mut commands, 0);
    let click = render(&mut output, 17000);
    let delay = output.limiter.delay();
    assert!(click[..delay].iter().all(|&s| s == 0.));
    let click = &click[delay..];
    assert_eq!(starts(click), [19, 4019, 8019, 12019, 16019]);
    assert_eq!(click[19], click[16019]);
    assert_ne!(click[19], click[4019]);
    assert_eq!(listen.read(17000), vec![[0., 0.]; 17000]);
    output.shared.metronome.accent.store(0, Relaxed);
    output.shared.metronome.volume.store(-12, Relaxed);
    play(&mut output, &mut commands, 0);
    let quiet = render(&mut output, 4400);
    let quiet = &quiet[delay..];
    assert_eq!(quiet[19], quiet[4019]);
    assert!((quiet[19] / click[4019] - db_to_lin(-6.)).abs() < 1e-6);
}

#[test]
fn two_bars_in_three_eight_end_inside_the_callback_and_record_only_from_the_audible_downbeat() {
    let mut session = Session::default();
    session.project.tempo.num = 3;
    session.project.tempo.den = 8;
    let (output, mut commands) = engine(&session);
    let mut output = output.with_metronome();
    output.plan.latency = 11;
    play(&mut output, &mut commands, 2);
    let shared = output.shared.clone();
    assert!(!shared.metronome.accepts(Instant::now()));
    let lead = render(&mut output, 11999);
    let lead = &lead[output.limiter.delay()..];
    assert_eq!(starts(lead), [11, 2011, 4011, 6011, 8011, 10011]);
    assert_eq!(lead[11], lead[6011]);
    assert_ne!(lead[11], lead[2011]);
    assert_eq!(shared.clock.get(), (false, 0.));
    let first =
        shared.metronome.origin + Duration::from_nanos(shared.metronome.start.load(Relaxed));
    assert_eq!(
        shared.metronome.progress(first + Duration::from_secs(1)),
        Some(Progress {
            bar: 2,
            bars: 2,
            beat: 2,
            beats: 3
        })
    );
    assert!(render(&mut output, 65).iter().all(|&v| v == 0.));
    assert_eq!(output.state.sample(), 64);
    let at = shared.clock.anchor().unwrap().at;
    assert!(!shared.metronome.accepts(at - Duration::from_nanos(1)));
    assert!(shared.metronome.accepts(at));
    assert_eq!(shared.metronome.progress(at), None);
    assert!(shared.clock.get().0);
}

#[test]
fn stopping_a_count_clears_queued_beats_and_a_new_request_rejects_an_old_reply() {
    let (output, mut commands) = engine(&Session::default());
    let mut output = output.with_metronome();
    output.plan.latency = 128;
    play(&mut output, &mut commands, 1);
    render(&mut output, 64);
    let during = Instant::now();
    assert!(commands.push(ClockMsg::Stop).is_ok());
    output.shared.metronome.cancel();
    // A worker still holding the armed view must not record a late input.
    assert!(!output.shared.metronome.accepts(during));
    assert_eq!(output.shared.metronome.progress(during), None);
    assert!(render(&mut output, 18000).iter().all(|&v| v == 0.));
    assert_eq!(output.shared.clock.get(), (false, 0.));
    let controls = &output.shared.metronome;
    let old = controls.request(true).unwrap();
    controls.request(true).unwrap();
    controls.skip(old);
    assert!(!controls.accepts(Instant::now()));
}

#[test]
fn a_ramp_a_meter_change_and_a_short_loop_keep_beats_on_the_rendered_frames() {
    let mut session = Session::default();
    session.perf.song = Some(SongTransport {
        timeline: true,
        ..Default::default()
    });
    session.project.tempo_changes.push(TempoChange {
        tick: 960,
        bpm: 240.,
        ramp: true,
    });
    session.project.meter_changes.push(MeterChange {
        bar: 2,
        num: 3,
        den: 8,
    });
    session.project.loop_region = Some(LoopRegion {
        start: 3840,
        end: 4560,
    });
    let (output, mut commands) = engine(&session);
    let mut output = output.with_metronome();
    output.shared.metronome.enabled.store(true, Relaxed);
    play(&mut output, &mut commands, 0);
    let click = render(&mut output, 13000);
    let click = &click[output.limiter.delay()..];
    // 4000 ln(2) frames to the first quarter, then 2000 per quarter.
    assert_eq!(
        starts(click),
        [0, 2772, 4772, 6772, 8772, 9772, 10272, 11272, 11772, 12772]
    );
    assert_eq!(click[0], click[8772]);
    assert_eq!(click[0], click[10272]);
}
