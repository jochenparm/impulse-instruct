//! What the app plays, as mono samples from the private sound server, and
//! what a test measures in them.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

/// The private server's sample rate (`module-null-sink rate=48000`).
pub const RATE: u32 = 48_000;

/// `secs` seconds of the app's output (`km_out`), mixed to mono, recorded
/// from now on through `parec` with `pulse_env` (the private server).
pub fn record(pulse_env: &[(&str, String)], secs: f64) -> Vec<f32> {
    let mut bytes = vec![0u8; (secs * f64::from(RATE)) as usize * 4];
    let deadline = Duration::from_secs_f64(secs) + Duration::from_secs(5);
    let mut parec = Command::new("parec")
        .args([
            "-d",
            "km_out.monitor",
            "--raw",
            "--format=float32le",
            "--channels=1",
        ])
        .arg(format!("--rate={RATE}"))
        .env_clear()
        .envs(pulse_env.iter().map(|(k, v)| (k, v)))
        .stdout(Stdio::piped())
        .spawn()
        .expect("parec (pulseaudio-utils) runs");
    read_capture(&mut parec, &mut bytes, deadline).expect("parec delivers the recording");
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| f32::from_le_bytes(b))
        .collect()
}

fn read_capture(parec: &mut Child, bytes: &mut [u8], deadline: Duration) -> io::Result<()> {
    let mut stdout = parec.stdout.take().expect("piped");
    let (done, completed) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = done.send(stdout.read_exact(bytes));
        });
        let read = completed.recv_timeout(deadline);
        let _ = parec.kill();
        parec.wait()?;
        read.map_err(|e| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("km_out.monitor capture exceeded {deadline:?}: {e}"),
            )
        })?
    })
}

/// The app's output (`km_out`) from its start until [`Recorder::finish`],
/// for sound whose moment a test does not know beforehand.
pub struct Recorder {
    parec: Child,
    reader: JoinHandle<Vec<u8>>,
}

impl Recorder {
    pub fn start(pulse_env: &[(&str, String)]) -> Recorder {
        let mut parec = Command::new("parec")
            .args(["-d", "km_out.monitor", "--raw", "--format=float32le"])
            .args(["--channels=1", &format!("--rate={RATE}")])
            .env_clear()
            .envs(pulse_env.iter().map(|(k, v)| (k, v)))
            .stdout(Stdio::piped())
            .spawn()
            .expect("parec (pulseaudio-utils) runs");
        let mut out = parec.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            // Ends when parec is stopped.
            let _ = out.read_to_end(&mut bytes);
            bytes
        });
        Recorder { parec, reader }
    }

    /// Mono samples at [`RATE`] from the start until now.
    pub fn finish(mut self) -> Vec<f32> {
        let _ = self.parec.kill();
        let _ = self.parec.wait();
        let bytes = self.reader.join().expect("the recording");
        let floats = bytes.as_chunks::<4>().0.iter();
        floats.map(|&b| f32::from_le_bytes(b)).collect()
    }
}

/// Plays mono `samples` at [`RATE`] into the private server's microphone
/// (`km_mic`; the app records its monitor) and returns once they played.
pub fn play(pulse_env: &[(&str, String)], samples: &[f32]) {
    let mut pacat = Command::new("pacat")
        .args([
            "--playback",
            "-d",
            "km_mic",
            "--raw",
            "--format=float32le",
            "--channels=1",
        ])
        .arg(format!("--rate={RATE}"))
        .env_clear()
        .envs(pulse_env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .spawn()
        .expect("pacat (pulseaudio-utils) runs");
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    pacat
        .stdin
        .take()
        .expect("piped")
        .write_all(&bytes)
        .expect("pacat takes the samples");
    // Its input closed, pacat plays what it holds to the end and stops.
    let status = pacat.wait().expect("pacat ends");
    assert!(status.success(), "pacat failed: {status}");
}

/// `secs` seconds of a sine at `hz`, at [`RATE`], peak 0.3.
pub fn sine(hz: f32, secs: f32) -> Vec<f32> {
    let n = (secs * RATE as f32) as usize;
    (0..n)
        .map(|i| 0.3 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin())
        .collect()
}

/// The loudest `len` samples in a row of `samples` (by their energy), or
/// all of them when there are fewer.
pub fn loudest(samples: &[f32], len: usize) -> &[f32] {
    if samples.len() <= len {
        return samples;
    }
    let energy = |w: &[f32]| w.iter().map(|s| s * s).sum::<f32>();
    let mut sum = energy(&samples[..len]);
    let (mut best, mut at) = (sum, 0);
    for start in 1..=samples.len() - len {
        sum += samples[start + len - 1].powi(2) - samples[start - 1].powi(2);
        if sum > best {
            (best, at) = (sum, start);
        }
    }
    &samples[at..at + len]
}

/// The part of `samples` from the first to the last sample louder than a
/// twentieth of the loudest: a recording without the silence around it.
pub fn sounding(samples: &[f32]) -> &[f32] {
    let floor = peak(samples) / 20.0;
    let loud = |s: &f32| s.abs() > floor;
    match (
        samples.iter().position(loud),
        samples.iter().rposition(loud),
    ) {
        (Some(first), Some(last)) => &samples[first..=last],
        _ => &[],
    }
}

/// The highest absolute sample.
pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, s| m.max(s.abs()))
}

/// The pitch of mono `samples`, by the app's own detector; `None` when silent
/// or without one.
pub fn pitch_hz(samples: &[f32], rate: u32) -> Option<f32> {
    kapellmeister::audio::analysis::detect_pitch_hz(samples, rate as f32).map(|(hz, _)| hz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a4_measures_440_hz_and_silence_has_no_pitch() {
        let hz = pitch_hz(&sine(440.0, 0.5), RATE).unwrap();
        assert!((hz - 440.0).abs() < 440.0 * 0.005, "{hz}");
        assert_eq!(pitch_hz(&vec![0.0; RATE as usize], RATE), None);
    }

    #[test]
    fn the_loudest_stretch_is_where_the_tone_is() {
        let mut samples = vec![0.0; 1000];
        samples.extend(sine(880.0, 0.05));
        samples.extend(vec![0.0; 1000]);
        let tone = loudest(&samples, 2400);
        assert_eq!(tone.as_ptr(), samples[1000..].as_ptr());
        assert_eq!(loudest(&samples[..10], 2400).len(), 10);
    }

    #[test]
    fn what_sounds_is_cut_from_the_silence_around_it() {
        let samples = [0.0, 0.001, 0.5, 0.0, -0.4, 0.002, 0.0];
        assert_eq!(sounding(&samples), &[0.5, 0.0, -0.4]);
        assert!(sounding(&[0.0; 4]).is_empty());
    }

    #[test]
    fn the_peak_is_the_loudest_sample_either_way() {
        assert_eq!(peak(&[0.1, -0.7, 0.3]), 0.7);
        assert_eq!(peak(&[]), 0.0);
    }

    #[test]
    fn a_stalled_capture_times_out_and_reaps_the_reader() {
        use rustix::process::{Pid, WaitOptions, waitpid};

        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = cat.stdin.take().unwrap();
        input.write_all(&[1]).unwrap();
        // Close stdin even if a regression makes read_capture wait forever.
        let (finished, release) = mpsc::channel::<()>();
        let guard = std::thread::spawn(move || {
            let _ = release.recv_timeout(Duration::from_secs(5));
            drop(input);
        });
        let result = read_capture(&mut cat, &mut [0; 4], Duration::from_millis(50));
        drop(finished);
        guard.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            waitpid(Some(Pid::from_child(&cat)), WaitOptions::NOHANG).unwrap_err(),
            rustix::io::Errno::CHILD
        );
    }
}
