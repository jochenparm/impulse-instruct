//! Arrangement automation follows the Timeline independently of clip placement.
use super::{BusId, InsertId, Track};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationMode {
    #[default]
    Read,
    Write,
    Latch,
    Touch,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LaneTarget {
    Volume,
    Pan,
    Send {
        bus: BusId,
    },
    /// The track instrument when insert is absent.
    Parameter {
        insert: Option<InsertId>,
        id: u32,
    },
}

impl LaneTarget {
    pub fn available(self, track: &Track) -> bool {
        match self {
            Self::Volume | Self::Pan => true,
            Self::Send { bus } => track.sends.iter().any(|s| s.bus == bus),
            Self::Parameter { insert, .. } => track.parameter_plugin(insert).is_some(),
        }
    }

    pub(crate) fn check_points(self, points: &[LanePoint]) -> Result<(), String> {
        if let Some(p) = points
            .iter()
            .find(|p| !self.accepts(p.value) || !(-1.0..=1.0).contains(&p.curve))
        {
            return Err(format!(
                "invalid automation value or curve at tick {}",
                p.tick
            ));
        }
        Ok(())
    }

    pub(super) fn accepts(self, value: f64) -> bool {
        match self {
            Self::Volume | Self::Send { .. } => (0.0..=2.0).contains(&value),
            Self::Pan => (-1.0..=1.0).contains(&value),
            Self::Parameter { .. } => value.is_finite(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LanePoint {
    pub tick: u32,
    pub value: f64,
    /// Bend toward the next value. Zero gives a straight line.
    #[serde(
        default,
        deserialize_with = "crate::model::modulation::null_as_default"
    )]
    #[schemars(range(min=-1.0,max=1.0))]
    pub curve: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelineLane {
    pub target: LaneTarget,
    pub enabled: bool,
    pub mode: AutomationMode,
    pub points: Vec<LanePoint>,
}

impl TimelineLane {
    pub(crate) fn check(&self, track: &Track) -> Result<(), String> {
        if !self.target.available(track) {
            return Err(format!(
                "automation needs a connected target on {}",
                track.id
            ));
        }
        if self.points.is_empty() || !self.points.windows(2).all(|p| p[0].tick < p[1].tick) {
            return Err("a Timeline lane needs points in strictly increasing tick order".into());
        }
        self.target.check_points(&self.points)
    }

    /// Hold each end value beyond the line. An enabled lane always has a point.
    pub fn value_at(&self, tick: f64) -> Option<f64> {
        let i = self.points.partition_point(|p| f64::from(p.tick) <= tick);
        if i == 0 {
            return Some(self.points.first()?.value);
        }
        let a = self.points[i - 1];
        let Some(b) = self.points.get(i) else {
            return Some(a.value);
        };
        let t = (tick - f64::from(a.tick)) / f64::from(b.tick - a.tick);
        let t = t + a.curve * t * (1. - t);
        Some(a.value * (1. - t) + b.value * t)
    }
}
