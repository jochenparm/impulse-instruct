//! Parameters as the app sees them: plain values, read from the controller.

use std::collections::HashMap;

use km_ipc::wire::ParamInfo;
use vst3::ComPtr;
use vst3::Steinberg::Vst::ParameterInfo_::ParameterFlags_::{
    kCanAutomate, kIsHidden, kIsProgramChange, kIsReadOnly,
};
use vst3::Steinberg::Vst::{
    IEditController, IEditControllerTrait, IUnitInfo, IUnitInfoTrait, ParamID, ParameterInfo,
    UnitID, UnitInfo, kRootUnitId,
};
use vst3::Steinberg::kResultOk;

use super::wide;

/// Every parameter the plugin shows and lets a host set, but for program
/// changes: programs are presets.
pub fn list(controller: &ComPtr<IEditController>) -> Vec<ParamInfo> {
    let groups = groups(controller);
    let mut params = Vec::new();
    // SAFETY: the controller is live and used on the main thread; `info` is
    // plain data (all-zero is valid) and a valid out-pointer.
    unsafe {
        for index in 0..controller.getParameterCount() {
            let mut info: ParameterInfo = std::mem::zeroed();
            if controller.getParameterInfo(index, &mut info) != kResultOk
                || info.flags & (kIsHidden | kIsReadOnly | kIsProgramChange) != 0
            {
                continue;
            }
            let plain = |normalized| controller.normalizedParamToPlain(info.id, normalized);
            params.push(ParamInfo {
                id: info.id,
                name: wide(&info.title),
                group: groups.get(&info.unitId).cloned().unwrap_or_default(),
                min: plain(0.0),
                max: plain(1.0),
                default: plain(info.defaultNormalizedValue),
                value: plain(controller.getParamNormalized(info.id)),
                unit: wide(&info.units),
                steps: info.stepCount.max(0) as u32,
                automatable: info.flags & kCanAutomate != 0,
                assumed: false,
            });
        }
    }
    params
}

/// The path of every unit ("Scene A/Osc 1"), if the plugin has units.
fn groups(controller: &ComPtr<IEditController>) -> HashMap<UnitID, String> {
    let Some(units) = controller.cast::<IUnitInfo>() else {
        return HashMap::new();
    };
    let mut named: HashMap<UnitID, (UnitID, String)> = HashMap::new();
    // SAFETY: as in `list`.
    unsafe {
        for index in 0..units.getUnitCount() {
            let mut info: UnitInfo = std::mem::zeroed();
            if units.getUnitInfo(index, &mut info) == kResultOk {
                named.insert(info.id, (info.parentUnitId, wide(&info.name)));
            }
        }
    }
    named
        .keys()
        .map(|&id| {
            // From the unit up to (not including) the root; the length
            // bound ends a parent cycle.
            let mut names = Vec::new();
            let mut at = id;
            while at != kRootUnitId
                && names.len() < 16
                && let Some((parent, name)) = named.get(&at)
            {
                names.push(name.as_str());
                at = *parent;
            }
            names.reverse();
            (id, names.join("/"))
        })
        .collect()
}

/// How one parameter's plain value becomes its normalized value: linear,
/// through two points taken from the plugin when it is activated, so the
/// audio thread never has to ask the controller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlainRange {
    pub id: ParamID,
    /// Plain value at the low end, and its normalized value.
    pub(super) min: f64,
    pub(super) low: f64,
    /// Normalized per plain.
    pub(super) slope: f64,
}

impl PlainRange {
    pub fn normalized(&self, plain: f64) -> f64 {
        (self.low + (plain - self.min) * self.slope).clamp(0.0, 1.0)
    }
}

/// The mapping of every parameter whose plain range is not 0..1 already,
/// sorted by id.
pub fn plain_ranges(controller: &ComPtr<IEditController>) -> Vec<PlainRange> {
    let mut ranges = Vec::new();
    // SAFETY: as in `list`.
    unsafe {
        for index in 0..controller.getParameterCount() {
            let mut info: ParameterInfo = std::mem::zeroed();
            if controller.getParameterInfo(index, &mut info) != kResultOk {
                continue;
            }
            let id = info.id;
            let min = controller.normalizedParamToPlain(id, 0.0);
            let max = controller.normalizedParamToPlain(id, 1.0);
            // Also skips an empty or NaN range, which then passes through.
            if (min, max) == (0.0, 1.0)
                || max.partial_cmp(&min) != Some(std::cmp::Ordering::Greater)
            {
                continue;
            }
            let low = controller.plainParamToNormalized(id, min);
            let high = controller.plainParamToNormalized(id, max);
            ranges.push(PlainRange {
                id,
                min,
                low,
                slope: (high - low) / (max - min),
            });
        }
    }
    ranges.sort_by_key(|range| range.id);
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_values_map_linearly_and_stay_in_range() {
        let semitones = PlainRange {
            id: 1,
            min: -24.0,
            low: 0.0,
            slope: 1.0 / 48.0,
        };
        assert_eq!(semitones.normalized(-24.0), 0.0);
        assert_eq!(semitones.normalized(0.0), 0.5);
        assert_eq!(semitones.normalized(24.0), 1.0);
        assert_eq!(semitones.normalized(100.0), 1.0);
        assert_eq!(semitones.normalized(-100.0), 0.0);
    }
}
