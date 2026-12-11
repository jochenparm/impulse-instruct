//! A cancelled preview keeps its render slot until the helper returns.
use crate::library::{Job, Preview};

#[derive(Default)]
pub(super) enum Render {
    #[default]
    Idle,
    Preparing(Job<Preview>),
    Discarding(Job<Preview>),
}

impl Render {
    pub(super) fn start(&mut self, render: impl FnOnce() -> Job<Preview>) {
        if matches!(self, Self::Idle) {
            *self = Self::Preparing(render());
        }
    }

    pub(super) fn cancel(&mut self) {
        if let Self::Preparing(job) = self {
            *self = Self::Discarding(job.clone());
        }
    }

    pub(super) fn take_ready(&mut self) -> Option<Result<Preview, String>> {
        let job = match self {
            Self::Idle => return None,
            Self::Preparing(job) | Self::Discarding(job) => job,
        };
        let result = job.outcome()?;
        let play = matches!(self, Self::Preparing(_));
        *self = Self::Idle;
        play.then_some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::engine::EngineApi;
    use crate::engine::preview;
    use crate::ui::next::browser::{Browser, catalog::Group};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn resetting_after_the_display_deadline_silences_a_stalled_full_queue() {
        let (sink, mut player) = preview::rings();
        let engine = EngineApi {
            previews: Some(sink.clone()),
            ..EngineApi::default()
        };
        // A pre-existing clip also fills the return ring when the callback resumes.
        sink.play(vec![[0.125; 2]; 2]).unwrap();
        player.take_cues();
        let mut browser = Browser::default();
        let job = Job::spawn("preview before reset", || {
            Ok(Preview {
                frames: vec![[0.75; 2]].into(),
                waveform: vec![0.75],
                sample_rate: 48_000,
            })
        });
        assert!(job.wait(Duration::from_secs(5)).unwrap().is_ok());
        browser.rendering.start(|| job);
        browser.poll_preview(Some(&sink), || Some(48_000));
        assert_eq!(browser.waveform, [0.75]);

        // No callback takes the first Play or the ones that fill its cue ring.
        for _ in 1..8 {
            sink.play(vec![[0.75; 2]]).unwrap();
        }
        assert!(sink.play(vec![[0.75; 2]]).is_err());
        browser.preview_deadline = Some(std::time::Instant::now());
        browser.poll_preview(Some(&sink), || Some(48_000));
        assert!(!browser.preview_playing());
        browser.reset(&engine);

        let mix = |player: &mut preview::Player| {
            let (mut left, mut right) = ([0.0], [0.0]);
            player.take_cues();
            player.mix(&mut left, &mut right);
            [left[0], right[0]]
        };
        assert_eq!(mix(&mut player), [0.0; 2], "reset sounded a stale preview");

        sink.play(vec![[0.25; 2]; 2]).unwrap();
        sink.stop().unwrap();
        sink.play(vec![[0.5; 2]; 2]).unwrap();
        assert_eq!(mix(&mut player), [0.5; 2], "the latest Play follows Stop");
        sink.stop().unwrap();
        assert_eq!(mix(&mut player), [0.0; 2], "Stop ends the current clip");
    }

    #[test]
    fn cancelled_render_holds_the_slot_across_selection_and_project_changes() {
        let select = |browser: &mut Browser, engine: &EngineApi| {
            browser.select((Group::Sounds, "other".into()), engine);
        };
        for cancel in [Browser::stop, select, Browser::reset] {
            exercise_cancel(cancel);
        }
    }

    fn exercise_cancel(cancel: fn(&mut Browser, &EngineApi)) {
        let mut browser = Browser::default();
        let engine = EngineApi::default();
        let (sink, mut player) = preview::rings();
        let (started, running) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let rendered = |value| Preview {
            frames: vec![[value; 2]].into(),
            waveform: vec![value],
            sample_rate: 48_000,
        };
        let job = Job::spawn("blocked preview", move || {
            started.send(()).unwrap();
            blocked.recv().unwrap();
            Ok(rendered(0.75))
        });
        browser.rendering.start(|| job.clone());
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        cancel(&mut browser, &engine);
        assert!(matches!(browser.rendering, Render::Discarding(_)));
        for id in ["one", "two", "three"] {
            browser.select((Group::Sounds, id.into()), &engine);
            browser
                .rendering
                .start(|| panic!("a second renderer started"));
        }
        browser.reset(&engine);
        browser
            .rendering
            .start(|| panic!("project reset freed the busy slot"));
        release.send(()).unwrap();
        assert!(job.wait(Duration::from_secs(5)).unwrap().is_ok());
        browser.poll_preview(Some(&sink), || Some(48_000));
        let mut left = [0.0];
        let mut right = [0.0];
        player.take_cues();
        player.mix(&mut left, &mut right);
        assert_eq!((left, right), ([0.0], [0.0]));
        assert!(browser.waveform.is_empty());

        let next = Job::spawn("new preview", move || Ok(rendered(0.25)));
        browser.rendering.start(|| next.clone());
        assert!(next.wait(Duration::from_secs(5)).unwrap().is_ok());
        browser.poll_preview(Some(&sink), || Some(48_000));
        player.take_cues();
        player.mix(&mut left, &mut right);
        assert_eq!((left, right), ([0.25], [0.25]));
        assert_eq!(browser.waveform, [0.25]);
    }
}
