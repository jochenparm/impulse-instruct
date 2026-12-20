//! Recording controls are transient. Each pass owns its source lanes until
//! transport stop or disarm commits all written ranges in one project edit.
use super::{
    AutomationMode, LanePoint, LaneTarget, LoopRegion, Performance, Project, TimelineLane, Track,
    TrackId,
};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AutomationArm {
    pub punch_in: bool,
    pub punch_out: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutomationPass {
    pub(crate) id: Arc<()>,
    start: u64,
    region: Option<LoopRegion>,
    looped: bool,
    arm: AutomationArm,
    rides: BTreeMap<(TrackId, LaneTarget), Ride>,
}

#[derive(Clone, Debug, PartialEq)]
struct Ride {
    source: Arc<TimelineLane>,
    written: Arc<TimelineLane>,
    held: Option<(u64, f64)>,
    // Sorted, disjoint ranges remain visible after a Touch release.
    spans: Vec<(u32, u32)>,
}

impl LaneTarget {
    fn initial(self, t: &Track) -> Option<f64> {
        Some(match self {
            Self::Volume => f64::from(t.mix.gain),
            Self::Pan => f64::from(t.mix.pan),
            Self::Send { bus } => f64::from(t.sends.iter().find(|s| s.bus == bus)?.level),
            Self::Parameter { insert: None, id } => *t.instrument.as_ref()?.params.get(&id)?,
            Self::Parameter {
                insert: Some(insert),
                id,
            } => *t.inserts.iter().find(|i| i.id == insert)?.params.get(&id)?,
        })
    }
}

impl AutomationPass {
    pub(crate) fn begin(project: &Project, perf: &Performance, tick: u64) -> Option<Self> {
        let arm = perf.automation_arm?;
        let song = perf
            .song
            .as_ref()
            .filter(|s| s.timeline && perf.playing && perf.audition.is_none())?;
        let region = project.loop_region;
        let mut pass = Self {
            id: Arc::new(()),
            start: song.start,
            region,
            looped: region.is_some() && !project.loop_disabled,
            arm,
            rides: BTreeMap::new(),
        };
        let start = perf
            .timeline_pass
            .as_ref()
            .map_or(tick, |p| p.start.max(tick));
        for t in &project.tracks {
            if song.overrides.contains(&t.id) {
                continue;
            }
            for line in &t.automation_lanes {
                if !line.enabled
                    || line.mode == AutomationMode::Read
                    || (t.frozen.is_some() && matches!(line.target, LaneTarget::Parameter { .. }))
                {
                    continue;
                }
                let held = (line.mode == AutomationMode::Write).then(|| {
                    let value = line.target.initial(t).unwrap_or_else(|| {
                        line.value_at(pass.position(start) as f64)
                            .unwrap_or_default()
                    });
                    (start, value)
                });
                pass.rides.insert(
                    (t.id, line.target),
                    Ride {
                        source: line.clone(),
                        written: line.clone(),
                        held,
                        spans: Vec::new(),
                    },
                );
            }
        }
        (!pass.rides.is_empty()).then_some(pass)
    }

    pub(crate) fn matches(&self, project: &Project) -> bool {
        self.region == project.loop_region
            && self.looped == (project.loop_region.is_some() && !project.loop_disabled)
            && self.rides.iter().all(|(&(track, _), ride)| {
                project.track(track).is_some_and(|t| {
                    t.automation_lanes
                        .iter()
                        .any(|l| Arc::ptr_eq(&ride.source, l))
                })
            })
    }

    pub(crate) fn contains(&self, track: TrackId, target: LaneTarget) -> bool {
        self.rides.contains_key(&(track, target))
    }

    pub(crate) fn holding(&self, track: TrackId, target: LaneTarget, tick: u64) -> Option<f64> {
        let (from, value) = self.rides.get(&(track, target))?.held?;
        let pos = self.position(tick);
        let inside = self.region.is_none_or(|r| {
            (!self.arm.punch_in || pos >= u64::from(r.start))
                && (!self.arm.punch_out || pos < u64::from(r.end))
        });
        (from <= tick && inside).then_some(value)
    }

    pub(crate) fn value_at(&self, track: TrackId, target: LaneTarget, tick: u64) -> Option<f64> {
        let ride = self.rides.get(&(track, target))?;
        self.holding(track, target, tick)
            .or_else(|| ride.written.value_at(self.position(tick) as f64))
    }

    fn position(&self, tick: u64) -> u64 {
        let pos = tick.saturating_sub(self.start);
        if let Some(r) = self
            .region
            .filter(|r| self.looped && pos >= u64::from(r.end))
        {
            return u64::from(r.start) + (pos - u64::from(r.start)) % u64::from(r.end - r.start);
        }
        pos
    }

    /// The last turn wins. A constant held across any number of wraps
    /// covers at most two ranges, including the first pickup.
    fn ranges(&self, from: u64, to: u64) -> [(u32, u32); 2] {
        let mut parts = [(0, 0); 2];
        if from >= to {
            return parts;
        }
        let first = self.position(from);
        let last = first.saturating_add(to - from);
        let mut lo = 0;
        let mut hi = u64::from(u32::MAX);
        if let Some(r) = self.region {
            if self.arm.punch_in {
                lo = u64::from(r.start);
            }
            if self.arm.punch_out || self.looped {
                hi = u64::from(r.end);
            }
            if self.looped && last > hi {
                parts[1] = (
                    r.start,
                    (u64::from(r.start) + (last - hi).min(u64::from(r.end - r.start))) as u32,
                );
            }
        }
        parts[0] = (first.max(lo).min(hi) as u32, last.min(hi) as u32);
        parts
    }

    fn extend(&self, ride: &Ride, end: u64) -> Arc<TimelineLane> {
        let mut line = ride.written.clone();
        if let Some((from, value)) = ride.held {
            for (lo, hi) in self.ranges(from, end) {
                if lo < hi {
                    Arc::make_mut(&mut line).hold(lo, hi, value);
                }
            }
        }
        line
    }

    pub(crate) fn touch(
        &mut self,
        track: TrackId,
        target: LaneTarget,
        tick: u64,
        value: Option<f64>,
    ) -> Result<(), String> {
        let key = (track, target);
        let Some(ride) = self.rides.get(&key) else {
            return Err("arm a writable Timeline lane first".into());
        };
        if value.is_none() && ride.source.mode != AutomationMode::Touch {
            return Ok(());
        }
        if value.is_some_and(|v| !target.accepts(v)) {
            return Err("invalid automation value".into());
        }
        let tick = ride.held.map_or(tick, |(t, _)| t.max(tick));
        let end = if value.is_none() && ride.held.is_some_and(|(t, _)| t == tick) {
            tick.saturating_add(1)
        } else {
            tick
        };
        let written = self.extend(ride, end);
        let ranges = ride.held.map(|(from, _)| self.ranges(from, end));
        let ride = self.rides.get_mut(&key).unwrap();
        ride.written = written;
        if let Some(ranges) = ranges {
            for (lo, hi) in ranges {
                if lo < hi {
                    let left = ride.spans.partition_point(|&(_, b)| b < lo);
                    let right = ride.spans.partition_point(|&(a, _)| a <= hi);
                    let span = ride.spans[left..right]
                        .iter()
                        .fold((lo, hi), |(lo, hi), &(a, b)| (lo.min(a), hi.max(b)));
                    ride.spans.splice(left..right, [span]);
                }
            }
        }
        ride.held = value.map(|v| (tick, v));
        Ok(())
    }

    pub(crate) fn written_ticks(
        &self,
        track: TrackId,
        target: LaneTarget,
        end: u64,
    ) -> impl Fn(u32) -> bool + '_ {
        let ride = &self.rides[&(track, target)];
        let active = ride
            .held
            .map(|(from, _)| self.ranges(from, end))
            .unwrap_or_default();
        move |tick| {
            let at = ride.spans.partition_point(|&(_, hi)| hi <= tick);
            ride.spans.get(at).is_some_and(|&(lo, _)| lo <= tick)
                || active.iter().any(|&(lo, hi)| (lo..hi).contains(&tick))
        }
    }

    pub(crate) fn preview(
        &self,
        track: TrackId,
        target: LaneTarget,
        end: u64,
    ) -> Option<Arc<TimelineLane>> {
        Some(self.extend(self.rides.get(&(track, target))?, end))
    }

    pub(crate) fn finish(&self, project: &mut Project, end: u64) {
        for t in &mut project.tracks {
            for i in 0..t.automation_lanes.len() {
                let old = &t.automation_lanes[i];
                if let Some(new) = self.preview(t.id, old.target, end)
                    && new != *old
                {
                    Arc::make_mut(t).automation_lanes[i] = new;
                }
            }
        }
    }
}

impl TimelineLane {
    /// Subdivide the quadratic without changing its shape on either side.
    fn split(&mut self, tick: u32) {
        let Err(i) = self.points.binary_search_by_key(&tick, |p| p.tick) else {
            return;
        };
        let Some(value) = self.value_at(f64::from(tick)) else {
            return;
        };
        let mut curve = 0.;
        if i > 0 && i < self.points.len() {
            let a = self.points[i - 1];
            let u = f64::from(tick - a.tick) / f64::from(self.points[i].tick - a.tick);
            let c = a.curve;
            self.points[i - 1].curve = (c * u / (1. + c * (1. - u))).clamp(-1., 1.);
            curve = (c * (1. - u) / (1. - c * u)).clamp(-1., 1.);
        }
        self.points.insert(i, LanePoint { tick, value, curve });
    }

    fn hold(&mut self, lo: u32, hi: u32, value: f64) {
        if lo > 0 {
            self.split(lo - 1);
        }
        self.split(hi);
        let left = self.points.partition_point(|p| p.tick < lo);
        let right = self.points.partition_point(|p| p.tick < hi);
        if left > 0 {
            self.points[left - 1].curve = 0.;
        }
        let a = LanePoint {
            tick: lo,
            value,
            curve: 0.,
        };
        let b = (lo + 1 < hi).then_some(LanePoint { tick: hi - 1, ..a });
        self.points.splice(left..right, std::iter::once(a).chain(b));
    }
}
