//! Tracks which window preferences have reached disk.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};

use super::state::WindowState;

const RETRY_DELAY: Duration = Duration::from_secs(3);
// Project shutdown runs after the window closes. A slow preferences disk must let it run.
const CLOSE_BUDGET: Duration = Duration::from_millis(500);

struct Save {
    window: WindowState,
    dir: PathBuf,
    done: Sender<io::Result<WindowState>>,
}

pub(super) struct WindowFile {
    saved: WindowState,
    retry_at: Option<Instant>,
    jobs: Sender<Save>,
    pending: Option<Receiver<io::Result<WindowState>>>,
}

impl WindowFile {
    pub(super) fn new(saved: WindowState) -> Self {
        Self::with_writer(saved, WindowState::save)
    }

    fn with_writer(
        saved: WindowState,
        write: impl Fn(&WindowState, &Path) -> io::Result<()> + Send + 'static,
    ) -> Self {
        // Only close can queue a second snapshot behind an unfinished write.
        let (jobs, queue) = bounded::<Save>(2);
        if let Err(why) = std::thread::Builder::new()
            .name("window preferences".into())
            .spawn(move || {
                for job in queue {
                    let result = write(&job.window, &job.dir);
                    let _ = job.done.send(result.map(|()| job.window));
                }
            })
        {
            log::warn!("Could not start window preferences writer: {why}");
        }
        Self {
            saved,
            retry_at: None,
            jobs,
            pending: None,
        }
    }

    pub(super) fn flush(
        &mut self,
        window: WindowState,
        data_dir: &Path,
        now: Instant,
        closing: bool,
    ) {
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(result) => self.record(result, now),
                Err(TryRecvError::Disconnected) => {
                    self.record(Err(io::Error::other("writer stopped")), now)
                }
                // The next frame will supply the latest state. On close the final
                // state must follow the write even if it matches the old file.
                Err(TryRecvError::Empty) if !closing => return,
                Err(TryRecvError::Empty) => (),
            }
        }
        if self.pending.is_none()
            && (window == self.saved || (!closing && self.retry_at.is_some_and(|at| now < at)))
        {
            return;
        }

        let (done, reply) = bounded(1);
        let save = Save {
            window,
            dir: data_dir.to_owned(),
            done,
        };
        if let Err(why) = self.jobs.try_send(save) {
            self.record(Err(io::Error::other(why.to_string())), now);
        } else if closing {
            let result = reply
                .recv_deadline(now + CLOSE_BUDGET)
                .unwrap_or_else(|e| Err(io::Error::other(e)));
            self.record(result, now);
        } else {
            self.pending = Some(reply);
        }
    }

    fn record(&mut self, result: io::Result<WindowState>, now: Instant) {
        self.pending = None;
        match result {
            Ok(window) => {
                self.saved = window;
                self.retry_at = None;
            }
            Err(why) => {
                log::warn!("Could not save window preferences: {why}");
                self.retry_at = Some(now + RETRY_DELAY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::next::state::View;
    use std::{fs, time::SystemTime};

    fn finish(file: &mut WindowFile, now: Instant) {
        let reply = file.pending.take().unwrap();
        file.record(reply.recv_timeout(RETRY_DELAY).unwrap(), now);
    }

    #[test]
    fn slow_save_keeps_the_window_free_and_close_queues_the_last_view() {
        let (wrote, seen) = bounded(2);
        let (release, held) = bounded(1);
        let initial = WindowState::default();
        let zoomed = WindowState {
            roll_zoom: 2.,
            ..initial
        };
        let mut file = WindowFile::with_writer(initial, move |window, _| {
            wrote.send(*window).unwrap();
            if *window == zoomed {
                held.recv_timeout(RETRY_DELAY).unwrap();
            }
            Ok(())
        });

        let dir = Path::new(".");
        let now = Instant::now();
        file.flush(zoomed, dir, now, false);
        assert_eq!(seen.recv_timeout(RETRY_DELAY).unwrap(), zoomed);
        file.flush(
            WindowState {
                roll_zoom: 3.,
                ..initial
            },
            dir,
            now,
            false,
        );
        assert!(
            file.jobs.is_empty(),
            "intermediate frames accumulated writes"
        );

        // The last zoom undoes the first. Even with the close budget exhausted
        // it must run after the held write if the process is still alive.
        file.flush(initial, dir, now - CLOSE_BUDGET, true);
        assert!(file.retry_at.is_some());
        release.send(()).unwrap();
        assert_eq!(seen.recv_timeout(RETRY_DELAY).unwrap(), initial);
    }

    #[test]
    fn failed_write_retries_the_latest_state_and_close_skips_the_delay() {
        let scratch = std::env::temp_dir().join(format!(
            "km-window-retry-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&scratch).unwrap();
        let data = scratch.join("data");
        let initial = WindowState::default();
        let timeline = WindowState {
            view: View::Timeline,
            ..initial
        };
        let studio = WindowState {
            view: View::Studio,
            ..initial
        };
        let now = Instant::now();
        let mut file = WindowFile::new(initial);
        file.flush(initial, &data, now, false);
        assert!(!data.exists());

        // A regular file in place of the data directory makes the write fail.
        fs::write(&data, b"blocked").unwrap();
        file.flush(timeline, &data, now, false);
        finish(&mut file, now);
        fs::remove_file(&data).unwrap();
        file.flush(studio, &data, now + RETRY_DELAY / 2, false);
        assert!(!data.exists());
        let next = now + RETRY_DELAY;
        file.flush(studio, &data, next, false);
        finish(&mut file, next);
        assert_eq!(WindowState::load(&data), studio);

        // A new edit fails after a successful retry. Closing saves it at once.
        fs::rename(&data, scratch.join("previous")).unwrap();
        fs::write(&data, b"blocked").unwrap();
        file.flush(timeline, &data, next, false);
        finish(&mut file, next);
        fs::remove_file(&data).unwrap();
        file.flush(timeline, &data, next, true);
        assert_eq!(WindowState::load(&data), timeline);
        fs::remove_dir_all(scratch).unwrap();
    }
}
