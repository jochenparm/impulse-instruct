//! What the app plays, as mono samples from the private sound server, and
//! what a test measures in them.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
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

    fn sine(hz: f32, secs: f32) -> Vec<f32> {
        let n = (secs * RATE as f32) as usize;
        (0..n)
            .map(|i| 0.3 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin())
            .collect()
    }

    #[test]
    fn a4_measures_440_hz_and_silence_has_no_pitch() {
        let hz = pitch_hz(&sine(440.0, 0.5), RATE).unwrap();
        assert!((hz - 440.0).abs() < 440.0 * 0.005, "{hz}");
        assert_eq!(pitch_hz(&vec![0.0; RATE as usize], RATE), None);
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
