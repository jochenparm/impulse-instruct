//! Tracks which window preferences have reached disk.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use super::state::WindowState;

const RETRY_DELAY: Duration = Duration::from_secs(3);

pub(super) struct WindowFile {
    saved: WindowState,
    retry_at: Option<Instant>,
}

impl WindowFile {
    pub(super) fn new(saved: WindowState) -> Self {
        Self {
            saved,
            retry_at: None,
        }
    }

    pub(super) fn flush(
        &mut self,
        window: WindowState,
        data_dir: &Path,
        now: Instant,
        closing: bool,
    ) {
        if window == self.saved || (!closing && self.retry_at.is_some_and(|at| now < at)) {
            return;
        }
        match window.save(data_dir) {
            Ok(()) => {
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
        fs::remove_file(&data).unwrap();
        file.flush(studio, &data, now + RETRY_DELAY / 2, false);
        assert!(!data.exists());
        let next = now + RETRY_DELAY;
        file.flush(studio, &data, next, false);
        assert_eq!(WindowState::load(&data), studio);

        // A new edit fails after a successful retry. Closing saves it at once.
        fs::rename(&data, scratch.join("previous")).unwrap();
        fs::write(&data, b"blocked").unwrap();
        file.flush(timeline, &data, next, false);
        fs::remove_file(&data).unwrap();
        file.flush(timeline, &data, next, true);
        assert_eq!(WindowState::load(&data), timeline);
        fs::remove_dir_all(scratch).unwrap();
    }
}
