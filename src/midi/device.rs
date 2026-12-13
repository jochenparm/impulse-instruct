//! Named hardware controls. Only the user can approve SysEx, in Studio or in the file.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The longest SysEx frame, F0 to F7, a parameter may use. The MIDI monitor
/// keeps this much of every packet, so it sees any parameter's whole frame.
pub const SYSEX_FRAME_MAX: usize = 256;

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceDefinition {
    pub name: String,
    #[serde(default)]
    pub parameters: BTreeMap<String, Parameter>,
    /// Program change numbers are zero-based, as on the wire.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub programs: BTreeMap<u8, String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub min: u16,
    pub max: u16,
    /// Device files store SysEx payloads without the leading F0 or trailing F7.
    pub message: Message,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    Cc {
        #[schemars(range(max = 127))]
        controller: u8,
    },
    Nrpn {
        #[schemars(range(max = 16383))]
        number: u16,
    },
    /// A manufacturer-specific message with literal data and parameter placeholders.
    Sysex { template: Vec<TemplateByte> },
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TemplateByte {
    Literal(u8),
    Variable(Variable),
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Variable {
    Channel,
    ValueLsb,
    ValueMsb,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct DeviceProfile {
    #[serde(rename = "reviewed")]
    legacy_reviewed: bool,
    device: DeviceDefinition,
    #[serde(skip)]
    review: Review,
}

// Keep a user's decisions separate from generated files and handwritten charts.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Review {
    digest: [u8; 32],
    profile: bool,
    sysex: BTreeSet<String>,
}

impl DeviceProfile {
    pub fn unreviewed(device: DeviceDefinition) -> Result<Self, String> {
        if device.name.trim().is_empty()
            || (device.parameters.is_empty() && device.programs.is_empty())
        {
            return Err("a device needs a name and at least one parameter or program".into());
        }
        if device
            .programs
            .iter()
            .any(|(n, name)| *n > 127 || name.trim().is_empty())
        {
            return Err("each named program needs a number in 0..=127 and a name".into());
        }
        for (name, param) in &device.parameters {
            if name.trim().is_empty() {
                return Err("empty parameter name".into());
            }
            param.check().map_err(|why| format!("{name}: {why}"))?;
        }
        Ok(Self {
            legacy_reviewed: false,
            device,
            review: Review::default(),
        })
    }

    pub fn definition(&self) -> &DeviceDefinition {
        &self.device
    }

    pub fn reviewed(&self) -> bool {
        self.review.profile
    }

    pub fn sysex_reviewed(&self, name: &str) -> bool {
        self.review.sysex.contains(name)
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        self.review.digest
    }

    pub(crate) fn set_review(
        &mut self,
        dir: &Path,
        id: &str,
        message: Option<&str>,
        checked: bool,
    ) -> Result<(), String> {
        // The review file is replaced atomically. Lock the stable chart across check and write.
        let file = profile_path(dir, id)?;
        let chart = std::fs::File::open(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        chart
            .try_lock()
            .map_err(|e| format!("Cannot lock {} for review: {e}", file.display()))?;
        let mut current = self.check_current(dir, id)?;
        if let Some(name) = message {
            if !self
                .device
                .parameters
                .get(name)
                .is_some_and(|p| matches!(p.message, Message::Sysex { .. }))
            {
                return Err(format!("unknown SysEx parameter {name}"));
            }
            if checked {
                current.review.sysex.insert(name.into());
            } else {
                current.review.sysex.remove(name);
            }
        } else {
            current.review.profile = checked;
        }
        let path = file.with_extension("review");
        let data = serde_json::to_vec(&current.review).map_err(|e| e.to_string())?;
        crate::paths::write_file(&path, &data, true)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        self.review = current.review;
        Ok(())
    }

    fn check_current(&self, dir: &Path, id: &str) -> Result<Self, String> {
        let current = load_profile(dir, id)?;
        if &current != self {
            return Err("Device profile changed. Reload profiles before continuing.".into());
        }
        Ok(current)
    }
}

impl Parameter {
    fn check(&self) -> Result<(), &'static str> {
        if self.min > self.max || self.max > 16383 {
            return Err("invalid parameter range");
        }
        match &self.message {
            Message::Cc { controller } if *controller > 127 || self.max > 127 => {
                Err("CC controller and value must be in 0..=127")
            }
            Message::Nrpn { number } if *number > 16383 => Err("NRPN must be in 0..=16383"),
            Message::Sysex { template } => {
                if template.len() + 2 > SYSEX_FRAME_MAX {
                    return Err("a SysEx frame from F0 to F7 is at most 256 bytes");
                }
                if !matches!(template.first(), Some(TemplateByte::Literal(0..=127))) {
                    return Err("SysEx payload needs a manufacturer ID");
                }
                if matches!(template.first(), Some(TemplateByte::Literal(0)))
                    && !matches!(
                        template.get(1..3),
                        Some([TemplateByte::Literal(_), TemplateByte::Literal(_)])
                    )
                {
                    return Err("extended manufacturer ID needs three bytes");
                }
                if template
                    .iter()
                    .any(|b| matches!(b, TemplateByte::Literal(128..)))
                {
                    return Err("SysEx payload contains a status byte");
                }
                if !template
                    .iter()
                    .any(|b| matches!(b, TemplateByte::Variable(Variable::ValueLsb)))
                    || (self.max > 127
                        && !template
                            .iter()
                            .any(|b| matches!(b, TemplateByte::Variable(Variable::ValueMsb))))
                {
                    return Err("SysEx template cannot represent the parameter range");
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

pub fn profile_dir() -> PathBuf {
    crate::paths::data_dir().join("devices")
}

pub(crate) fn profile_path(dir: &Path, id: &str) -> Result<PathBuf, String> {
    if id.is_empty() || Path::new(id).file_name() != Some(id.as_ref()) {
        return Err("invalid device profile ID".into());
    }
    Ok(dir.join(format!("{id}.json")))
}

/// Load the user's file for a device ID (a filename stem).
pub fn load_profile(dir: &Path, id: &str) -> Result<DeviceProfile, String> {
    let file = profile_path(dir, id)?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Stored {
        #[serde(default)]
        reviewed: bool,
        device: DeviceDefinition,
    }
    let data = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let stored: Stored =
        serde_json::from_slice(&data).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut profile =
        DeviceProfile::unreviewed(stored.device).map_err(|e| format!("{}: {e}", file.display()))?;
    profile.legacy_reviewed = stored.reviewed;
    let digest = Sha256::digest(&data).into();
    profile.review.digest = digest;
    let path = file.with_extension("review");
    match std::fs::read(&path) {
        Ok(bytes) => {
            let review: Review =
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            if review.digest == digest {
                profile.review = review;
            }
            // Editing a legacy chart must never undo a user's revocation.
            return Ok(profile);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    if stored.reviewed {
        profile.review.profile = true;
        for (name, p) in &profile.device.parameters {
            if matches!(p.message, Message::Sysex { .. }) {
                profile.review.sysex.insert(name.clone());
            }
        }
    }
    Ok(profile)
}

/// Encode a named value as complete MIDI messages. Channels are zero-based.
pub fn encode_param(
    profile: &DeviceProfile,
    name: &str,
    channel: u8,
    value: u16,
) -> Result<Vec<Vec<u8>>, String> {
    let param = profile
        .device
        .parameters
        .get(name)
        .ok_or_else(|| format!("unknown parameter {name}"))?;
    if channel > 15 {
        return Err("MIDI channel must be in 0..=15".into());
    }
    if !(param.min..=param.max).contains(&value) {
        return Err(format!("{name} must be in {}..={}", param.min, param.max));
    }

    let lsb = (value & 127) as u8;
    let msb = (value >> 7) as u8;
    let cc = |controller, data| vec![0xB0 | channel, controller, data];
    Ok(match &param.message {
        Message::Cc { controller } => vec![cc(*controller, lsb)],
        Message::Nrpn { number } => vec![
            cc(99, (number >> 7) as u8),
            cc(98, (number & 127) as u8),
            cc(6, msb),
            cc(38, lsb),
        ],
        Message::Sysex { template } => {
            if !profile.sysex_reviewed(name) {
                return Err("review this SysEx message before sending it".into());
            }
            let mut bytes = Vec::with_capacity(template.len() + 2);
            bytes.push(0xF0);
            bytes.extend(template.iter().map(|b| match b {
                TemplateByte::Literal(n) => *n,
                TemplateByte::Variable(Variable::Channel) => channel,
                TemplateByte::Variable(Variable::ValueLsb) => lsb,
                TemplateByte::Variable(Variable::ValueMsb) => msb,
            }));
            bytes.push(0xF7);
            vec![bytes]
        }
    })
}

/// Identifiers of installed profiles, in the order shown in the device panel.
pub fn list_profiles(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && path.is_file()
            && let Some(id) = path.file_stem().and_then(|s| s.to_str())
        {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

/// The MIDI thread only takes messages produced by a named parameter or program.
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterSend {
    pub(super) label: std::sync::Arc<str>,
    pub(super) messages: Vec<Vec<u8>>,
}

#[cfg(test)]
#[test]
fn program_changes_use_only_named_programs_on_the_chosen_channel() {
    let profile = DeviceProfile::unreviewed(DeviceDefinition {
        name: "Rack synth".into(),
        programs: BTreeMap::from([(7, "Warm Pad".into())]),
        parameters: BTreeMap::new(),
    })
    .unwrap();
    let program = ParameterSend::program(&profile, 15, 7).unwrap();
    assert_eq!(program.messages, [[0xcf, 7]]);
    assert_eq!(&*program.label, "Rack synth · Warm Pad");
    assert!(ParameterSend::program(&profile, 16, 7).is_err());
    assert!(ParameterSend::program(&profile, 0, 8).is_err());
}

impl ParameterSend {
    pub(crate) fn program(
        profile: &DeviceProfile,
        channel: u8,
        number: u8,
    ) -> Result<Self, String> {
        let device = profile.definition();
        let name = device
            .programs
            .get(&number)
            .ok_or_else(|| format!("unknown program {number}"))?;
        if channel > 15 {
            return Err("MIDI channel must be in 0..=15".into());
        }
        Ok(Self {
            label: format!("{} · {name}", device.name).into(),
            messages: vec![vec![0xC0 | channel, number]],
        })
    }

    pub fn prepare(
        profile: &DeviceProfile,
        name: &str,
        channel: u8,
        value: u16,
    ) -> Result<Self, String> {
        Ok(Self {
            label: format!("{} · {name}", profile.definition().name).into(),
            messages: encode_param(profile, name, channel, value)?,
        })
    }
}

/// Queue one parameter change using the device file currently on disk.
pub fn send(
    shared: &crate::conductor::Shared,
    id: &str,
    port: &str,
    name: &str,
    channel: u8,
    value: u16,
) -> Result<(), String> {
    send_in(shared, &profile_dir(), id, port, name, channel, value)
}

pub(crate) fn send_in(
    shared: &crate::conductor::Shared,
    dir: &Path,
    id: &str,
    port: &str,
    name: &str,
    channel: u8,
    value: u16,
) -> Result<(), String> {
    let profile = load_profile(dir, id)?;
    let param = ParameterSend::prepare(&profile, name, channel, value)?;
    let status = shared.routing();
    let outputs = status.ports.iter().filter(|p| p.output);
    let port = super::router::find_port(outputs, port)
        .ok_or_else(|| format!("no MIDI output destination named {port}"))?;
    shared.midi(super::io::MidiRequest::Device {
        port: port.clone(),
        param,
    })
}

pub(crate) fn send_displayed(
    shared: &crate::conductor::Shared,
    id: &str,
    displayed: &DeviceProfile,
    port: &super::router::PortInfo,
    param: ParameterSend,
) -> Result<(), String> {
    displayed.check_current(&profile_dir(), id)?;
    if !port.output || !shared.routing().ports.contains(port) {
        return Err(format!("MIDI output {} is no longer available", port.name));
    }
    shared.midi(super::io::MidiRequest::Device {
        port: port.clone(),
        param,
    })
}
