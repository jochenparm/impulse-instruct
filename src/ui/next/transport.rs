//! Transport controls for the new window's top bar.

mod metronome;
mod recording;
pub(super) use recording::input_name;

use super::{kit, kit::icon::Icon, tokens};
use egui::{ComboBox, DragValue, Response, Ui};

use crate::command::Command;
use crate::conductor::{ClockSource, Handle, View};
use crate::model::PPQ;
use crate::ui::probe;

/// The conductor receives one edit when the user finishes adjusting a value.
#[derive(Default)]
pub(super) struct Transport {
    pub(super) recording: recording::Bar,
    bpm: Option<f64>,
    numerator: Option<u8>,
    swing_percent: Option<f64>,
}

fn committed<T: Copy + PartialEq>(
    response: &Response,
    pending: &mut Option<T>,
    edited: T,
    current: T,
) -> Option<T> {
    if response.changed() {
        *pending = Some(edited);
    }
    if response.dragged() {
        return None;
    }
    pending.take().filter(|value| *value != current)
}

/// While recording, show the pass an incoming note will join. The render
/// head can be in the next loop while the current one is still audible.
pub(super) fn position(handle: &Handle, view: &View) -> (bool, f64) {
    if view.session.perf.recording()
        && let Some(tick) = handle
            .shared()
            .clock
            .recording_tick(std::time::Instant::now())
    {
        return (true, tick);
    }
    handle.clock()
}

/// A following clock owns the tempo; otherwise the audio callback reports
/// the rate of the song or timeline it is actually playing.
pub(super) fn tempo_source(handle: &Handle, view: &View) -> Option<(&'static str, f64)> {
    match view.tempo_source {
        Some(ClockSource::Midi) => Some(("MIDI", view.effective_bpm)),
        Some(ClockSource::Link) => Some(("Link", view.effective_bpm)),
        None => handle
            .shared()
            .clock
            .anchor()
            .filter(|anchor| anchor.rate > 0.0 && view.has_tempo_markers_at(anchor.tick))
            .map(|anchor| ("Song", anchor.rate * 60.0 / f64::from(PPQ))),
    }
}

impl Transport {
    /// With `tiles`, also the Playing at, Swing and Position tiles; then
    /// their width, the gaps before them included.
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        view: &View,
        tiles: bool,
        selection: &super::selection::EditSelection,
        page: (super::state::View, crate::model::TimelineRecord),
    ) -> Option<f32> {
        let playing = view.session.perf.playing;
        for (label, id, icon, active, command) in [
            ("Play", "transport.play", Icon::Play, playing, Command::Play),
            (
                "Stop",
                "transport.stop",
                Icon::Stop,
                !playing,
                Command::Stop,
            ),
        ] {
            if kit::icon_button(ui, id, label, icon, active)
                .on_hover_text(kit::shortcuts::Action::PlayStop.entry().tip(ui.ctx()))
                .clicked()
            {
                handle.user(label, command);
            }
        }

        if ui.ctx().content_rect().width() >= tokens::RECORD_INLINE_WIDTH {
            self.recording.show(ui, handle, view, selection, page);
        }
        let tempo = view.session.project.tempo;
        let source = tempo_source(handle, view);
        let source = source.filter(|&(_, bpm)| {
            view.tempo_source.is_some() || format!("{bpm:.1}") != format!("{:.1}", tempo.bpm)
        });
        let mut playing_at = 0.0;
        if let Some((source, bpm)) = source.filter(|_| tiles) {
            let start = ui.min_rect().right();
            kit::stat(ui, "Playing at", |ui| {
                let label = ui.label(format!("{source} {bpm:.1} BPM"));
                probe::identify(&label, "transport.tempo.source");
            });
            playing_at = ui.min_rect().right() - start;
        }
        let caption = if source.is_some() {
            "Project tempo"
        } else {
            "Tempo"
        };
        kit::stat(ui, caption, |ui| {
            let mut bpm = self.bpm.unwrap_or(tempo.bpm);
            let edit = ui.add(
                DragValue::new(&mut bpm)
                    .range(20.0..=400.0)
                    .speed(0.25)
                    .fixed_decimals(1)
                    .update_while_editing(false)
                    .suffix(" BPM"),
            );
            probe::identify(&edit, "transport.tempo");
            if let Some(bpm) = committed(&edit, &mut self.bpm, bpm, tempo.bpm) {
                handle.user("Set tempo", Command::SetTempo { bpm });
            }
        });

        let click = &handle.shared().metronome;
        let count = click.progress(std::time::Instant::now());
        if let Some(progress) = count.filter(|_| !tiles) {
            metronome::progress(ui, progress);
        } else {
            kit::stat(ui, "Time", |ui| {
                let mut num = self.numerator.unwrap_or(tempo.num);
                let edit = ui
                    .add(
                        DragValue::new(&mut num)
                            .range(1..=32)
                            .speed(0.05)
                            .update_while_editing(false),
                    )
                    .on_hover_text("Beats per bar");
                probe::identify(&edit, "transport.meter.numerator");
                if let Some(num) = committed(&edit, &mut self.numerator, num, tempo.num) {
                    handle.user(
                        "Set time signature",
                        Command::SetMeter {
                            num,
                            den: tempo.den,
                        },
                    );
                }

                ui.label("/");
                let mut den = tempo.den;
                let picker = ComboBox::from_id_salt("transport.meter.denominator")
                    .width(tokens::ICON_SIZE)
                    .selected_text(den.to_string())
                    .show_ui(ui, |ui| {
                        for value in [1, 2, 4, 8, 16] {
                            let entry = ui.selectable_value(&mut den, value, value.to_string());
                            probe::identify(
                                &entry,
                                &format!("transport.meter.denominator.{value}"),
                            );
                        }
                    })
                    .response
                    .on_hover_text("The note value of one beat");
                probe::identify(&picker, "transport.meter.denominator");
                if den != tempo.den {
                    handle.user(
                        "Set time signature",
                        Command::SetMeter {
                            num: tempo.num,
                            den,
                        },
                    );
                }
            });
        }
        metronome::button(ui, click, !tiles);
        if !tiles {
            return None;
        }
        let start = ui.min_rect().right();
        kit::stat(ui, "Count-in", |ui| metronome::count_bars(ui, click));
        kit::stat(ui, "Swing", |ui| {
            let current = f64::from(tempo.swing) * 100.0;
            let mut percent = self.swing_percent.unwrap_or(current);
            let edit = ui
                .add(
                    DragValue::new(&mut percent)
                        .range(0.0..=100.0)
                        .speed(0.5)
                        .fixed_decimals(0)
                        .update_while_editing(false)
                        .suffix(" %"),
                )
                .on_hover_text("At 100 % the off-beat sixteenth sits at 75 % of its pair.");
            probe::identify(&edit, "transport.swing");
            if let Some(percent) = committed(&edit, &mut self.swing_percent, percent, current) {
                let swing = (percent / 100.0) as f32;
                if swing != tempo.swing {
                    handle.user("Set swing", Command::SetSwing { swing });
                }
            }
        });

        if let Some(progress) = count {
            metronome::progress(ui, progress);
        } else {
            let (_, tick) = position(handle, view);
            let at = match view.timeline_position(tick as u64) {
                Some(position) => view.project_at(tick).meter().position(position),
                None => view.bars(tick).position(tick as u64),
            };
            kit::stat(ui, "Position", |ui| {
                probe::identify(&ui.label(at), "transport.position");
            });
        }
        Some(playing_at + ui.min_rect().right() - start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::Session,
        conductor::{self, Anchor},
        model::TempoChange,
    };

    fn transport_tree(handle: &Handle, view: &View, tiles: bool) -> probe::Snapshot {
        let ctx = egui::Context::default();
        kit::font::install(&ctx);
        ctx.enable_accesskit();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            Transport::default().show(
                ui,
                handle,
                view,
                tiles,
                &Default::default(),
                Default::default(),
            );
        });
        output.textures_delta.clear();
        probe::snapshot(0, 1.0, &output.platform_output.accesskit_update.unwrap())
    }

    #[test]
    fn compact_tempo_names_the_project_value_when_following_a_clock() {
        let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let mut view = View::default();
        view.effective_bpm = 97.0;
        for (clock, caption) in [
            (None, "Tempo"),
            (Some(ClockSource::Midi), "Project tempo"),
            (Some(ClockSource::Link), "Project tempo"),
        ] {
            view.tempo_source = clock;
            let tree = transport_tree(&handle, &view, false);
            assert!(
                tree.nodes
                    .iter()
                    .any(|n| n.label.as_deref() == Some(caption)),
                "{clock:?}: expected {caption}"
            );
            assert!(
                tree.nodes
                    .iter()
                    .all(|n| n.id.as_deref() != Some("transport.tempo.source"))
            );
        }
    }

    #[test]
    fn playing_at_distinguishes_song_changes_and_preserves_external_sources() {
        let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let mut view = View::default();
        view.session.project.tempo.bpm = 120.04;
        view.session.project.tempo_changes.push(TempoChange {
            tick: 960,
            bpm: 130.0,
            ramp: false,
        });
        let shown = |view: &View, audible_bpm| {
            handle.shared().clock.set_anchor(Anchor {
                at: std::time::Instant::now(),
                tick: 0.0,
                rate: audible_bpm * f64::from(PPQ) / 60.0,
                end: None,
            });
            transport_tree(&handle, view, true)
                .nodes
                .into_iter()
                .find(|node| node.id.as_deref() == Some("transport.tempo.source"))
                .and_then(|n| n.label)
        };
        assert_eq!(shown(&view, 0.0), None);
        assert_eq!(shown(&view, 120.04), None);
        assert_eq!(shown(&view, 120.049), None);
        assert_eq!(shown(&view, 120.051).as_deref(), Some("Song 120.1 BPM"));
        view.effective_bpm = 120.04;
        for (clock, label) in [
            (ClockSource::Midi, "MIDI 120.0 BPM"),
            (ClockSource::Link, "Link 120.0 BPM"),
        ] {
            view.tempo_source = Some(clock);
            assert_eq!(shown(&view, 0.0).as_deref(), Some(label));
        }
        // A base-tempo edit can differ from the last rendered rate with no song marker.
        view.tempo_source = None;
        view.session.project.tempo_changes.clear();
        assert_eq!(shown(&view, 96.0), None);
    }

    #[test]
    fn last_song_marker_stays_audible_until_its_removal_lands() {
        use crate::command::{At, Author, Transaction};
        use std::time::{Duration, Instant};

        let mut session = Session::default();
        session.project.tempo_changes.push(TempoChange {
            tick: 3840,
            bpm: 96.0,
            ramp: false,
        });
        session.perf.playing = true;
        let (handle, _ports, _thread) = conductor::spawn(session, Box::new(|_| true));
        let clock = &handle.shared().clock;
        clock.set(true, 7560.0);
        let done = handle
            .submit(Transaction {
                author: Author::User,
                label: "Remove tempo marker".into(),
                at: At::NextBar,
                cmds: vec![Command::SetTempoChange {
                    tick: 3840,
                    bpm: None,
                    ramp: None,
                }],
            })
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(done.landing_bar, Some(7680));
        let prepared = handle.view();
        assert_eq!(prepared.upcoming.as_ref().unwrap().landing_bar, 7680);
        let set_anchor = |at, tick, bpm| {
            clock.set_anchor(Anchor {
                at,
                tick,
                rate: bpm * f64::from(PPQ) / 60.0,
                end: None,
            });
        };

        // One block crosses the bar: rendering has landed, but its audible anchor hasn't.
        set_anchor(Instant::now() + Duration::from_secs(3), 7679.0, 96.0);
        clock.set(true, 7681.0);
        let deadline = Instant::now() + Duration::from_secs(3);
        let landed = loop {
            let view = handle.view();
            if view.upcoming.is_none() {
                break view;
            }
            assert!(
                Instant::now() < deadline,
                "bar crossing was never published"
            );
            std::thread::park_timeout(Duration::from_millis(1));
        };
        assert_eq!(tempo_source(&handle, &prepared), Some(("Song", 96.0)));
        assert_eq!(tempo_source(&handle, &landed), Some(("Song", 96.0)));
        set_anchor(Instant::now(), 7680.0, 120.0);
        assert_eq!(tempo_source(&handle, &landed), None);

        for cmd in [Command::Stop, Command::Play] {
            handle
                .submit(Transaction {
                    author: Author::User,
                    label: "Restart playback".into(),
                    at: At::Now,
                    cmds: vec![cmd],
                })
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
        }
        set_anchor(Instant::now(), 0.0, 120.0);
        assert_eq!(tempo_source(&handle, &handle.view()), None);
    }
}
