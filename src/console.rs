//! Logging: records go to stderr (coloured on a terminal) and, when they
//! are this program's own or a warning, into a bounded list the console
//! pane shows.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Lines the console keeps; older ones drop off.
const KEEP: usize = 2000;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub level: log::Level,
    pub text: String,
}

static LINES: Mutex<VecDeque<Line>> = Mutex::new(VecDeque::new());
/// Lines ever pushed, so a viewer can tell when to repaint.
static PUSHED: AtomicU64 = AtomicU64::new(0);
/// Warnings and errors ever pushed: kept apart from the lines, which drop off.
static PROBLEMS: AtomicU64 = AtomicU64::new(0);

/// Add a line to the console.
pub fn push(level: log::Level, text: impl Into<String>) {
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    if lines.len() >= KEEP {
        lines.pop_front();
    }
    lines.push_back(Line {
        level,
        text: text.into(),
    });
    PUSHED.fetch_add(1, Ordering::Relaxed);
    if level <= log::Level::Warn {
        PROBLEMS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Lines ever pushed.
pub fn pushed() -> u64 {
    PUSHED.load(Ordering::Relaxed)
}

/// Warnings and errors ever pushed, also those no longer kept.
pub fn problems() -> u64 {
    PROBLEMS.load(Ordering::Relaxed)
}

/// A copy of the lines the console keeps, oldest first.
pub fn lines() -> Vec<Line> {
    let lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    lines.iter().cloned().collect()
}

/// What the clipboard library says at every start on a desktop without the
/// data-control protocol: it falls back to X11, which works.
const CLIPBOARD_FALLBACK: &str = "Tried to initialize the wayland data control protocol clipboard";

/// Whether a record belongs in the console: this program's own records, and
/// warnings or errors from anything but the clipboard library's fallback
/// notice.
pub fn shows(target: &str, level: log::Level, text: &str) -> bool {
    let fallback = target.starts_with("arboard") && text.starts_with(CLIPBOARD_FALLBACK);
    target.starts_with("kapellmeister") || (level <= log::Level::Warn && !fallback)
}

struct Tee(env_logger::Logger);

impl log::Log for Tee {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        self.0.enabled(metadata)
    }

    fn log(&self, record: &log::Record) {
        if !self.0.matches(record) {
            return;
        }
        self.0.log(record);
        let text = record.args().to_string();
        if shows(record.target(), record.level(), &text) {
            push(record.level(), text);
        }
    }

    fn flush(&self) {
        self.0.flush();
    }
}

/// Install the logger.  `RUST_LOG` can narrow what is recorded; `level` is
/// the global gate.
pub fn init(level: log::LevelFilter) {
    let logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("trace"))
            .format(|buf, record| {
                use std::io::Write;
                let ts = format!("{}", buf.timestamp_millis())
                    .replace('T', " ")
                    .trim_end_matches('Z')
                    .to_string();
                let msg = crate::log_fmt::colorize(&record.args().to_string());
                writeln!(buf, "{ts} {:5} {msg}", record.level())
            })
            .build();
    if log::set_boxed_logger(Box::new(Tee(logger))).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::{KEEP, lines, problems, push, shows};
    use log::Level;

    #[test]
    fn a_warning_stays_counted_after_newer_lines_push_it_out() {
        let opened = problems();
        push(Level::Warn, "first");
        for _ in 0..=KEEP {
            push(Level::Info, "later");
        }
        assert!(lines().iter().all(|l| l.text == "later"));
        assert_eq!(problems() - opened, 1);
        let opened = problems();
        assert_eq!(problems() - opened, 0);
        push(Level::Error, "again");
        assert_eq!(problems() - opened, 1);
    }

    #[test]
    fn the_clipboard_library_hides_only_its_start_up_fallback_notice() {
        // arboard 3.7.0's words and module paths.
        let fallback = "Tried to initialize the wayland data control protocol clipboard, \
            but failed. Falling back to the X11 clipboard protocol. The error was: none";
        assert!(!shows("arboard::platform::linux", Level::Warn, fallback));
        let timeout = "Could not hand the clipboard contents over to the clipboard manager. \
            The request timed out.";
        assert!(shows("arboard::platform::linux::x11", Level::Warn, timeout));
        assert!(shows("arboard::platform::linux", Level::Error, "failed"));
        assert!(shows("wgpu_core::device", Level::Warn, fallback));
        assert!(shows("kapellmeister::agent", Level::Debug, "a step"));
        assert!(!shows("wgpu_core::device", Level::Info, "a step"));
    }
}
