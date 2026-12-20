//! Stage a named hardware change with an agent turn. Resolve it again when the
//! turn lands: the track, its output or the user's device file may have changed.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use super::tools::Scope;
use crate::command::{Author, Session, writable_track};
use crate::conductor::Handle;
use crate::midi::device;
use crate::model::{MidiOut, TrackId};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceQuery {
    /// An installed profile ID, or null to discover IDs.
    pub device: Option<String>,
    /// Words that must all occur in a row, ignoring case.
    pub query: Option<String>,
}

fn parameter_row(name: &str, parameter: &device::Parameter, reviewed: bool) -> String {
    let review = match parameter.message {
        device::Message::Sysex { .. } if reviewed => " (reviewed)",
        device::Message::Sysex { .. } => " (user review required)",
        _ => "",
    };
    format!("{name} {}..={}{review}", parameter.min, parameter.max)
}

pub(super) fn list_device_parameters(
    dir: &Path,
    id: Option<&str>,
    query: Option<&str>,
) -> Result<String, String> {
    use super::tools::{listing, matches};
    let Some(id) = id else {
        let ids = device::list_profiles(dir)?
            .into_iter()
            .filter(|id| matches(id, query))
            .collect();
        return Ok(listing(ids, "device profiles"));
    };
    let profile =
        device::load_profile(dir, id).map_err(|_| format!("could not read device profile {id}"))?;
    let rows = profile
        .definition()
        .parameters
        .iter()
        .map(|(name, param)| parameter_row(name, param, profile.sysex_reviewed(name)))
        .filter(|row| matches(row, query))
        .collect();
    Ok(listing(rows, "device parameters"))
}

/// A small preview for the turn prompt. The read tool can search the full list.
pub(super) fn profile_overview(dir: &Path) -> Result<String, String> {
    const PROFILES: usize = 6;
    const ROW_BYTES: usize = 320;
    let ids = device::list_profiles(dir)?;
    if ids.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::from(
        "Installed hardware profiles. Use list_device_parameters for all names and ranges.",
    );
    for id in ids.iter().take(PROFILES) {
        let row = match device::load_profile(dir, id) {
            Ok(profile) => {
                let def = profile.definition();
                let sample = def
                    .parameters
                    .iter()
                    .take(3)
                    .map(|(name, p)| parameter_row(name, p, profile.sysex_reviewed(name)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{id} ({})  {sample}", def.name)
            }
            Err(_) => format!("{id} (unavailable)"),
        };
        out.push('\n');
        let end = row.floor_char_boundary(ROW_BYTES.min(row.len()));
        out.push_str(&row[..end]);
        if end < row.len() {
            out.push('…');
        }
    }
    if ids.len() > PROFILES {
        out.push_str(&format!("\n({} more profiles)", ids.len() - PROFILES));
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedDeviceChange {
    pub track: TrackId,
    /// ID of an installed device profile.
    pub device: String,
    /// Name of the parameter defined in the profile.
    pub parameter: String,
    /// The profile can further restrict this range.
    #[schemars(range(max = 16383))]
    pub value: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedDeviceChange {
    pub(crate) change: NamedDeviceChange,
    pub(crate) output: MidiOut,
    profiles: PathBuf,
    author: Author,
    scope: Scope,
}

impl NamedDeviceChange {
    fn output<'a>(
        &self,
        session: &'a Session,
        author: &Author,
        scope: Scope,
    ) -> Result<&'a MidiOut, String> {
        let track =
            writable_track(&session.project, author, self.track).map_err(|why| why.to_string())?;
        if track.frozen.is_some() {
            return Err(format!(
                "unfreeze {} before changing a device parameter",
                self.track
            ));
        }
        if scope == Scope::Player
            && !matches!((author, &track.owner), (Author::Agent(name), Some(owner)) if name == owner)
        {
            return Err(format!(
                "{} must be assigned to this player to send a device parameter",
                self.track
            ));
        }
        track
            .midi_out
            .as_ref()
            .ok_or_else(|| format!("{} has no MIDI output", self.track))
    }

    pub fn stage(
        self,
        session: &Session,
        author: &Author,
        scope: Scope,
        dir: &Path,
    ) -> Result<StagedDeviceChange, String> {
        let output = self.output(session, author, scope)?.clone();
        let profile = device::load_profile(dir, &self.device)?;
        device::encode_param(&profile, &self.parameter, output.channel, self.value)?;
        Ok(StagedDeviceChange {
            change: self,
            output,
            profiles: dir.to_owned(),
            author: author.clone(),
            scope,
        })
    }
}

impl StagedDeviceChange {
    pub fn send(&self, handle: &Handle) -> Result<(), String> {
        let view = handle.view();
        let output = self
            .change
            .output(&view.session, &self.author, self.scope)?;
        if *output != self.output {
            return Err(format!(
                "the MIDI output of {} changed during the turn",
                self.change.track
            ));
        }
        device::send_in(
            handle.shared(),
            &self.profiles,
            &self.change.device,
            &output.port,
            &self.change.parameter,
            output.channel,
            self.change.value,
        )
    }
}
