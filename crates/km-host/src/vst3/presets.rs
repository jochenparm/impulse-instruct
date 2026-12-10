//! A VST3 plugin's presets: the programs of each program list that a unit
//! uses, loaded through that unit's program-change parameter.

use std::collections::HashMap;

use km_ipc::wire::Preset;
use serde::{Deserialize, Serialize};
use vst3::ComPtr;
use vst3::Steinberg::Vst::ParameterInfo_::ParameterFlags_::kIsProgramChange;
use vst3::Steinberg::Vst::{
    IEditController, IEditControllerTrait, IUnitInfo, IUnitInfoTrait, ParamID, ParameterInfo,
    PresetAttributes, ProgramListID, ProgramListInfo, String128, UnitID, UnitInfo,
    kNoProgramListId,
};
use vst3::Steinberg::kResultOk;

use super::wide;

/// Where a program is: its list, its place there, and its name in case
/// the list was reordered.
#[derive(Serialize, Deserialize)]
struct Found {
    list: ProgramListID,
    index: i32,
    name: String,
}

/// A program list some unit switches with a program-change parameter.
struct Switched {
    list: ProgramListID,
    name: String,
    count: i32,
    param: ParamID,
}

/// Every program list the host can switch.
fn switched(controller: &ComPtr<IEditController>, units: &ComPtr<IUnitInfo>) -> Vec<Switched> {
    let mut lists_of: HashMap<UnitID, ProgramListID> = HashMap::new();
    let mut switch_of: HashMap<UnitID, ParamID> = HashMap::new();
    let mut found = Vec::new();
    // SAFETY: controller and unit info are the live plugin, used on the
    // main thread; the out-structs are plain data and valid when zeroed.
    unsafe {
        for index in 0..units.getUnitCount() {
            let mut info: UnitInfo = std::mem::zeroed();
            if units.getUnitInfo(index, &mut info) == kResultOk
                && info.programListId != kNoProgramListId
            {
                lists_of.insert(info.id, info.programListId);
            }
        }
        for index in 0..controller.getParameterCount() {
            let mut info: ParameterInfo = std::mem::zeroed();
            if controller.getParameterInfo(index, &mut info) == kResultOk
                && info.flags & kIsProgramChange != 0
            {
                switch_of.entry(info.unitId).or_insert(info.id);
            }
        }
        for index in 0..units.getProgramListCount() {
            let mut info: ProgramListInfo = std::mem::zeroed();
            if units.getProgramListInfo(index, &mut info) != kResultOk {
                continue;
            }
            let unit = lists_of.iter().find(|(_, list)| **list == info.id);
            if let Some(&param) = unit.and_then(|(unit, _)| switch_of.get(unit)) {
                found.push(Switched {
                    list: info.id,
                    name: wide(&info.name),
                    count: info.programCount.max(0),
                    param,
                });
            }
        }
    }
    found
}

fn program_name(units: &ComPtr<IUnitInfo>, list: ProgramListID, index: i32) -> Option<String> {
    let mut name: String128 = [0; 128];
    // SAFETY: as in `switched`; `name` is a valid out-buffer.
    let ok = unsafe { units.getProgramName(list, index, &mut name) } == kResultOk;
    ok.then(|| wide(&name))
}

/// The programs, named, with the instrument the plugin files each under
/// (or else its list's name) as the category.
pub fn list(controller: &ComPtr<IEditController>) -> Vec<Preset> {
    let Some(units) = controller.cast::<IUnitInfo>() else {
        return Vec::new();
    };
    let mut presets = Vec::new();
    for s in switched(controller, &units) {
        for index in 0..s.count {
            let Some(name) = program_name(&units, s.list, index) else {
                continue;
            };
            let mut kind: String128 = [0; 128];
            // SAFETY: as in `switched`.
            let filed = unsafe {
                units.getProgramInfo(s.list, index, PresetAttributes::kInstrument, &mut kind)
            } == kResultOk;
            let category = Some(if filed { wide(&kind) } else { s.name.clone() });
            let found = Found {
                list: s.list,
                index,
                name: name.clone(),
            };
            presets.push(Preset {
                id: serde_json::to_string(&found).unwrap_or_default(),
                name,
                category: category.filter(|c| !c.is_empty()),
            });
        }
    }
    presets
}

/// The program-change parameter and its normalized value that switch to
/// the program `id` names.
pub fn switch(controller: &ComPtr<IEditController>, id: &str) -> Result<(ParamID, f64), String> {
    let found: Found =
        serde_json::from_str(id).map_err(|_| format!("{id} is not a VST3 preset id"))?;
    let units = controller
        .cast::<IUnitInfo>()
        .ok_or("the plugin has no programs")?;
    let s = switched(controller, &units)
        .into_iter()
        .find(|s| s.list == found.list)
        .ok_or_else(|| format!("the plugin has no program list {}", found.list))?;
    let named = |index: i32| program_name(&units, s.list, index).as_deref() == Some(&found.name);
    let index = if (0..s.count).contains(&found.index) && named(found.index) {
        found.index
    } else {
        (0..s.count)
            .find(|&i| named(i))
            .ok_or_else(|| format!("the plugin has no program {}", found.name))?
    };
    let normalized = match s.count {
        0 | 1 => 0.0,
        count => f64::from(index) / f64::from(count - 1),
    };
    Ok((s.param, normalized))
}
