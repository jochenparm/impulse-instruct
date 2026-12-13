//! Clip-local ticks on the grid of the placement or scene that opened the editor.
use super::{Workspace, state};
use crate::{
    conductor::View,
    model::{Clip, Meter, PPQ, Placement, Project, SceneId, Track, bar_ticks},
};

#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub(super) struct ClipMeter<'a> {
    meter: Meter<'a>,
    // A trimmed placement at the start of the song can put clip zero before song zero.
    origin: i64,
    first_bar: i64,
}

impl<'a> ClipMeter<'a> {
    pub(super) fn new(meter: Meter<'a>, origin: i64) -> Self {
        let first_bar = if origin < 0 {
            origin.div_euclid(i64::from(bar_ticks(meter.num, meter.den)))
        } else {
            meter.bar_of(origin as u64) as i64
        };
        Self {
            meter,
            origin,
            first_bar,
        }
    }

    pub(super) fn base(project: &'a Project) -> Self {
        Self::new(
            Meter {
                changes: &[],
                ..project.meter()
            },
            0,
        )
    }

    fn placement(project: &'a Project, placement: &Placement, clip: &Clip) -> Self {
        // Splitting a repeat keeps the full elapsed offset. Only the unfinished
        // pass moves the clip's first visible bar line back from the split.
        let phase = placement.offset % clip.len;
        Self::new(
            project.meter(),
            i64::from(placement.start) - i64::from(phase),
        )
    }

    pub(super) fn bar_of(self, tick: u64) -> u64 {
        let at = self.origin.saturating_add_unsigned(tick);
        let bar = if at < 0 {
            at.div_euclid(i64::from(bar_ticks(self.meter.num, self.meter.den)))
        } else {
            self.meter.bar_of(at as u64) as i64
        };
        (bar - self.first_bar) as u64
    }

    fn bar_start(self, bar: u64) -> i64 {
        let bar = self.first_bar.saturating_add_unsigned(bar);
        let at = if bar < 0 {
            bar * i64::from(bar_ticks(self.meter.num, self.meter.den))
        } else {
            self.meter.tick_of_bar(bar as u64) as i64
        };
        at.saturating_sub(self.origin)
    }

    pub(super) fn tick_of_bar(self, bar: u64) -> u64 {
        self.bar_start(bar).max(0) as u64
    }

    pub(super) fn beat_ticks(self, tick: u64) -> u32 {
        let at = self.origin.saturating_add_unsigned(tick);
        let den = if at < 0 {
            self.meter.den
        } else {
            self.meter.signature_at(at as u64).1
        };
        PPQ * 4 / u32::from(den)
    }

    pub(super) fn beat_in_bar(self, tick: u64) -> u64 {
        let start = self.bar_start(self.bar_of(tick));
        (tick as i64 - start) as u64 / u64::from(self.beat_ticks(tick))
    }

    pub(super) fn next_beat(self, tick: u64) -> u64 {
        let bar = self.bar_of(tick);
        let beat = i64::from(self.beat_ticks(tick));
        let within_beat = (tick as i64 - self.bar_start(bar)).rem_euclid(beat);
        (tick + (beat - within_beat) as u64).min(self.tick_of_bar(bar + 1))
    }

    pub(super) fn bars_at_tick(self, tick: f64) -> f64 {
        let bar = self.bar_of(tick.max(0.0) as u64);
        let start = self.tick_of_bar(bar);
        bar as f64 + (tick - start as f64) / (self.tick_of_bar(bar + 1) - start) as f64
    }

    pub(super) fn tick_at_bars(self, bars: f64) -> f64 {
        let bar = bars.max(0.0) as u64;
        let start = self.tick_of_bar(bar);
        start as f64 + (bars - bar as f64) * (self.tick_of_bar(bar + 1) - start) as f64
    }
}

/// The chain slot sounding now and the absolute clock bar at which this occurrence began.
pub(super) fn current_slot(
    view: &View,
    project: &Project,
    playing: bool,
    tick: u64,
) -> Option<(usize, u64)> {
    let song = &project.song;
    let transport = view.session.perf.song.as_ref()?;
    if !playing || transport.timeline || tick < transport.start {
        return None;
    }
    let meter = view.bars(tick as f64);
    let first = meter.bar_of(transport.start);
    let elapsed = meter.bar_of(tick) - first;
    let index = song.slot_at(elapsed)?;
    let within = if song.looped {
        elapsed % song.bars()
    } else {
        elapsed
    };
    let before: u64 = song.slots[..index].iter().map(|s| u64::from(s.bars)).sum();
    Some((index, first + (elapsed - within) + before))
}

/// The current occurrence takes precedence. A stopped row has a known position only
/// if the chain uses that scene once.
pub(super) fn scene_meter<'a>(
    project: &'a Project,
    scene: SceneId,
    slot: Option<(usize, u64)>,
    clock: Meter<'a>,
) -> Option<ClipMeter<'a>> {
    if let Some((_, bar)) = slot.filter(|&(i, _)| project.song.slots[i].scene == scene) {
        return Some(ClipMeter::new(clock, clock.tick_of_bar(bar) as i64));
    }
    let mut bar = 0;
    let mut first = None;
    for slot in &project.song.slots {
        if slot.scene == scene && first.replace(bar).is_some() {
            return None;
        }
        bar += u64::from(slot.bars);
    }
    let meter = project.meter();
    first.map(|b| ClipMeter::new(meter, meter.tick_of_bar(b) as i64))
}

#[derive(Clone, Copy)]
pub(super) struct ClipPass<'a> {
    pub(super) phase: u32,
    pub(super) meter: ClipMeter<'a>,
    // Clock position of clip zero on its first pass, before any trim.
    pub(super) origin: i64,
}

/// Match the renderer: a placement starts at its offset; a live override starts at zero.
pub(super) fn active_pass<'a>(
    view: &'a View,
    project: &'a Project,
    track: &Track,
    clip: &Clip,
    playing: bool,
    tick: u64,
) -> Option<ClipPass<'a>> {
    if !playing {
        return None;
    }
    let (phase, origin) = view.clip_phase_and_origin_at(track.id, clip, tick)?;
    let meter = if let Some(position) = view.timeline_position(tick)
        && view
            .session
            .perf
            .song
            .as_ref()
            .is_some_and(|s| !s.overrides.contains(&track.id))
    {
        // A loop may jump into a trimmed placement. Its clip zero is in song coordinates,
        // even when counting back that far on the clock would cross the wrap.
        ClipMeter::new(project.meter(), position as i64 - i64::from(phase))
    } else if view.session.perf.song.is_some() {
        ClipMeter::new(view.bars(tick as f64), tick as i64 - i64::from(phase))
    } else {
        // A live launch starts its own bar, even when it falls between transport beats.
        ClipMeter::base(project)
    };
    Some(ClipPass {
        phase,
        origin,
        meter,
    })
}

impl Workspace {
    pub(super) fn clip_meter<'a>(
        &self,
        state: &state::WindowState,
        view: &'a View,
        project: &'a Project,
        track: &Track,
        clip: &Clip,
        clock: (bool, u64),
    ) -> (ClipMeter<'a>, Option<u32>) {
        use super::selection::Origin;
        let (playing, tick) = clock;
        let pass = active_pass(view, project, track, clip, playing, tick);
        if state.view == state::View::Timeline
            && let Some(Origin::Timeline(p)) = self.selection.origin
            && p.clip == clip.id
            && track.timeline.contains(&p)
        {
            return (
                ClipMeter::placement(project, &p, clip),
                pass.map(|p| p.phase),
            );
        }
        // An empty slot in the chain leaves the preceding clip playing, even
        // across a loop. The sounding pass still owns the editor's grid.
        if let Some(pass) = pass {
            return (pass.meter, Some(pass.phase));
        }
        if state.view == state::View::Scenes
            && let Some(Origin::Scene(id)) = self.selection.origin
            && let Some(scene) = project.scene(id)
            && scene.clips.get(&track.id) == Some(&clip.id)
            && let Some(meter) = scene_meter(
                project,
                scene.id,
                current_slot(view, project, playing, tick),
                view.bars(tick as f64),
            )
        {
            return (meter, None);
        }
        (ClipMeter::base(project), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{At, Author, Command, Session, Transaction, apply_tx},
        conductor,
        model::{ClipId, SongSlot, TrackId},
    };
    use std::sync::Arc;

    fn view(cmds: Vec<Command>, tick: u64) -> Arc<View> {
        let session = apply_tx(
            Session::default(),
            &Transaction {
                at: At::Now,
                author: Author::User,
                label: "Set up clip meter".into(),
                cmds,
            },
            tick,
        )
        .unwrap()
        .session;
        let (handle, _clock, _thread) = conductor::spawn(session, Box::new(|_| true));
        handle.view()
    }

    fn three_eight() -> Command {
        Command::SetMeterChange {
            bar: 2,
            num: Some(3),
            den: Some(8),
        }
    }

    #[test]
    fn repeated_scene_uses_the_sounding_slot_in_each_chain_pass() {
        let view = view(
            vec![
                Command::AddScene { name: "A".into() },
                Command::AddScene { name: "B".into() },
                three_eight(),
                Command::SetSong {
                    slots: [0, 1, 0]
                        .map(|i| SongSlot {
                            scene: SceneId(i),
                            bars: 1,
                        })
                        .to_vec(),
                    looped: true,
                },
                Command::PlaySong,
            ],
            35,
        );
        let project = &view.session.project;
        let clock = view.bars(35.0);
        let at = |tick| {
            scene_meter(
                project,
                SceneId(0),
                current_slot(&view, project, true, tick),
                clock,
            )
            .unwrap()
        };
        assert_eq!(at(35).tick_of_bar(1), 3840);
        let third = 35 + 3840 + 1440;
        for tick in [third, third + 6720] {
            let slot = current_slot(&view, project, true, tick).unwrap();
            assert_eq!(slot.0, 2);
            assert_eq!(clock.tick_of_bar(slot.1), tick);
            assert_eq!(at(tick).tick_of_bar(1), 1440);
            assert_eq!(at(tick).tick_of_bar(2), 1440 + 3840);
        }
        assert!(scene_meter(project, SceneId(0), None, clock).is_none());
        assert_eq!(
            scene_meter(project, SceneId(1), None, clock)
                .unwrap()
                .tick_of_bar(1),
            1440
        );
    }

    fn keys() -> Vec<Command> {
        vec![
            Command::AddTrack {
                name: "Keys".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: Some(1),
                notes: None,
                launch: Some(false),
            },
            three_eight(),
        ]
    }

    #[test]
    fn a_split_keeps_only_the_offset_within_the_selected_pass() {
        let mut cmds = keys();
        cmds.extend([
            Command::PlaceClip {
                clip: ClipId(1),
                start: 0,
                len: 10_000,
                offset: None,
            },
            Command::SplitPlacement {
                track: TrackId(0),
                start: 0,
                at: 3840,
            },
            Command::SplitPlacement {
                track: TrackId(0),
                start: 3840,
                at: 4200,
            },
        ]);
        let view = view(cmds, 0);
        let project = &view.session.project;
        let (track, clip) = project.clip(ClipId(1)).unwrap();
        for placement in &track.timeline[1..] {
            let meter = ClipMeter::placement(project, placement, clip);
            assert_eq!(meter.beat_ticks(0), 480);
            assert_eq!(meter.tick_of_bar(1), 1440);
        }
    }

    #[test]
    fn trimmed_playback_starts_inside_the_clip_even_before_song_zero() {
        let mut cmds = keys();
        cmds.extend([
            Command::PlaceClip {
                clip: ClipId(1),
                start: 5,
                len: 5000,
                offset: Some(487),
            },
            Command::SetLoopRegion {
                region: Some(crate::model::LoopRegion {
                    start: 1000,
                    end: 4700,
                }),
            },
            Command::PlayTimeline,
        ]);
        let view = view(cmds, 0);
        let project = &view.session.project;
        let (track, clip) = project.clip(ClipId(1)).unwrap();
        let pass = active_pass(&view, project, track, clip, true, 8).unwrap();
        assert_eq!((pass.phase, pass.origin), (490, -482));
        assert_eq!(pass.meter.next_beat(0), 482);
        assert_eq!(pass.meter.tick_of_bar(1), 482);
        assert_eq!(pass.meter.tick_of_bar(2), 482 + 3840);
        // The loop re-enters this same trimmed placement at song tick 1000.
        for tick in [1000, 4700, 8400] {
            let pass = active_pass(&view, project, track, clip, true, tick).unwrap();
            assert_eq!(pass.phase, 1482);
            assert_eq!(pass.meter.bar_of(u64::from(pass.phase)), 1);
            assert_eq!(pass.meter.tick_of_bar(1), 482);
        }
    }

    #[test]
    fn a_live_clip_launched_off_the_bar_keeps_the_base_signature() {
        let mut cmds = keys();
        cmds.extend([Command::LaunchClip { clip: ClipId(1) }, Command::Play]);
        let view = view(cmds, 7003);
        let project = &view.session.project;
        let (track, clip) = project.clip(ClipId(1)).unwrap();
        let pass = active_pass(&view, project, track, clip, true, 7123).unwrap();
        assert_eq!(pass.phase, 120);
        assert_eq!(pass.meter.beat_ticks(0), 960);
        assert_eq!(pass.meter.tick_of_bar(1), 3840);
        assert_eq!(pass.meter.tick_of_bar(2), 7680);
    }
}
