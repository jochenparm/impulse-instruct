//! Named hardware parameters. A generated definition can only create an unreviewed
//! profile. SysEx becomes available when the user sets `reviewed` in the device file.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The longest SysEx frame, F0 to F7, a parameter may use. The MIDI monitor
/// keeps this much of every packet, so it sees any parameter's whole frame.
pub const SYSEX_FRAME_MAX: usize = 256;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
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

#[derive(Debug, Serialize)]
pub struct DeviceProfile {
    reviewed: bool,
    device: DeviceDefinition,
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
            reviewed: false,
            device,
        })
    }

    pub fn definition(&self) -> &DeviceDefinition {
        &self.device
    }

    pub fn reviewed(&self) -> bool {
        self.reviewed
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
    profile.reviewed = stored.reviewed;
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
            if !profile.reviewed {
                return Err("review this device profile before sending SysEx".into());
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

/// The MIDI thread only takes device messages produced by a named parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterSend {
    pub(super) label: std::sync::Arc<str>,
    pub(super) messages: Vec<Vec<u8>>,
}

impl ParameterSend {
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
    if super::router::find(status.ports.iter().filter(|p| p.output), port).is_none() {
        return Err(format!("no MIDI output destination named {port}"));
    }
    shared.midi(super::io::MidiRequest::Device {
        port: port.into(),
        param,
    })
}
