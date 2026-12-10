use crate::audio::capture::{self, Input, Meter, Recording};

#[test]
fn stereo_input_stops_growing_while_the_fifty_ms_meter_keeps_moving() {
    // At 100 Hz the meter spans exactly five mono frames.
    let meter = Meter::new(100);
    let (mut input, mut samples) = Input::new(2, 3, meter.clone());
    input.write(&[i16::MIN, 0, 16384, 16384, i16::MIN, 16384]);
    assert_eq!(meter.peak(), 0.5);
    input.write(&[0.9f32, 0.9]);
    assert_eq!(meter.peak(), 0.9);
    input.write(&[0.0f32; 8]);
    assert_eq!(meter.peak(), 0.9);
    input.write(&[0.1f32, -0.1]);
    assert_eq!(meter.peak(), 0.0);
    assert_eq!(samples.slots(), 3);
    assert_eq!(
        samples
            .read_chunk(3)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [-0.5, 0.5, -0.25]
    );
}

#[test]
fn wave_uses_the_device_rate_and_clips_to_signed_pcm16() {
    let data = capture::wav(&Recording {
        sample_rate: 44_100,
        samples: vec![-2.0, -0.5, 0.0, 0.5, 2.0],
    });
    assert_eq!(&data[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize + 8,
        data.len()
    );
    assert_eq!(&data[8..16], b"WAVEfmt ");
    assert_eq!(&data[20..24], &[1, 0, 1, 0]);
    assert_eq!(u32::from_le_bytes(data[24..28].try_into().unwrap()), 44_100);
    assert_eq!(u32::from_le_bytes(data[28..32].try_into().unwrap()), 88_200);
    assert_eq!(&data[32..40], b"\x02\x00\x10\x00data");
    assert_eq!(u32::from_le_bytes(data[40..44].try_into().unwrap()), 10);
    let values: Vec<_> = data[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&p| i16::from_le_bytes(p))
        .collect();
    assert_eq!(values, [i16::MIN, -16384, 0, 16384, i16::MAX]);
}

#[test]
#[ignore = "requires a virtual input playing a 440 Hz tone, selected through KM_TEST_MIC"]
fn record_a_tone_from_the_selected_input_and_close_it() {
    use std::time::{Duration, Instant};
    let device = std::env::var("KM_TEST_MIC").expect("set KM_TEST_MIC to the test input");
    let capture = capture::start(Some(&device)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while capture.level() < 0.02 {
        assert!(Instant::now() < deadline, "no tone on the test input");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(250));
    let take = capture.stop();
    let first = take.samples.iter().position(|v| v.abs() > 0.02).unwrap();
    let tone = &take.samples[first..];
    assert!(tone.len() >= take.sample_rate as usize / 10);
    let crossings = tone
        .windows(2)
        .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
        .count();
    let hz = crossings as f32 * take.sample_rate as f32 / tone.len() as f32;
    assert!((hz - 440.0).abs() < 10.0, "input tone was {hz} Hz");
    assert_eq!(capture::wav(&take).len(), 44 + take.samples.len() * 2);
}
