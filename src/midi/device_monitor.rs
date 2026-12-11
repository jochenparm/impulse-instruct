//! Interpret a packet against the profile attached to its physical port.
//! The monitor worker loads files and decodes packets after the MIDI thread queues them.

use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use super::device::{DeviceProfile, Message, TemplateByte, Variable, load_profile, profile_dir};
use super::monitor::{Dir, Observed};
use crate::model::routing::Msg;

/// The optional interpretation of a raw monitor record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Decoded {
    Parameter { parameter: String, value: u16 },
    Program { program: String, value: u8 },
}

impl std::fmt::Display for Decoded {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parameter { parameter, value } => write!(out, "{parameter} = {value}"),
            Self::Program { program, value } => write!(out, "{program} (program {value})"),
        }
    }
}

/// A fresh assignment on a reconnect prevents an incomplete NRPN from crossing ports.
#[derive(Debug)]
pub struct PortProfile {
    pub id: String,
    profile: OnceLock<Option<DeviceProfile>>,
    nrpn: Mutex<[[Nrpn; 16]; 2]>,
}

impl PortProfile {
    pub fn new(id: String) -> Self {
        Self {
            id,
            profile: OnceLock::new(),
            nrpn: Mutex::default(),
        }
    }

    pub fn decode(&self, dir: Dir, message: Observed, sysex: &[u8]) -> Option<Decoded> {
        if !matches!(
            message,
            Observed::SysEx { .. } | Observed::Midi(Msg::Control { .. } | Msg::Program { .. })
        ) {
            return None;
        }
        let profile = self
            .profile
            .get_or_init(|| match load_profile(&profile_dir(), &self.id) {
                Ok(p) => Some(p),
                Err(why) => {
                    log::warn!("MIDI monitor: {why}");
                    None
                }
            })
            .as_ref()?;
        let definition = profile.definition();
        let control = match message {
            Observed::Midi(Msg::Program { program, .. }) => {
                let name = definition.programs.get(&program)?;
                return Some(Decoded::Program {
                    program: name.clone(),
                    value: program,
                });
            }
            Observed::Midi(Msg::Control {
                channel,
                controller,
                value,
            }) => {
                let mut nrpn = self.nrpn.lock().unwrap_or_else(|e| e.into_inner());
                let state = nrpn[usize::from(dir == Dir::Out)].get_mut(usize::from(channel))?;
                Some((controller, value, state.receive(controller, value)))
            }
            // The start of a longer packet is not a frame, even if it ends in F7.
            Observed::SysEx { sysex_bytes } if sysex_bytes != sysex.len() => return None,
            Observed::SysEx { .. } => None,
            _ => return None,
        };
        let mut matched = definition.parameters.iter().filter_map(|(name, param)| {
            let value = match (&param.message, control) {
                (Message::Cc { controller }, Some((cc, value, _))) if *controller == cc => {
                    u16::from(value)
                }
                (Message::Nrpn { number }, Some((_, _, Some((selected, value)))))
                    if *number == selected =>
                {
                    value
                }
                (Message::Sysex { template }, None) => decode_sysex(template, sysex)?,
                _ => return None,
            };
            (param.min..=param.max)
                .contains(&value)
                .then_some((name, value))
        });
        let (name, value) = matched.next()?;
        // Overlapping definitions do not identify a unique parameter.
        if matched.next().is_some() {
            return None;
        }
        Some(Decoded::Parameter {
            parameter: name.clone(),
            value,
        })
    }
}

/// A Data Entry LSB completes the 14-bit value encoded by device::encode_param.
/// Never combine a stale Data Entry MSB with a newly selected parameter.
#[derive(Clone, Copy, Debug, Default)]
struct Nrpn {
    number_msb: Option<u8>,
    number_lsb: Option<u8>,
    data_msb: Option<u8>,
}

impl Nrpn {
    fn receive(&mut self, cc: u8, value: u8) -> Option<(u16, u16)> {
        let pair = |hi: u8, lo: u8| (u16::from(hi) << 7) | u16::from(lo);
        match cc {
            99 => {
                self.number_msb = Some(value);
                self.data_msb = None;
            }
            98 => {
                self.number_lsb = Some(value);
                self.data_msb = None;
            }
            6 => self.data_msb = Some(value),
            38 => {
                return Some((
                    pair(self.number_msb?, self.number_lsb?),
                    pair(self.data_msb?, value),
                ));
            }
            // An RPN selection replaces NRPN, Reset All Controllers clears both.
            100 | 101 | 121 => *self = Self::default(),
            _ => {}
        }
        None
    }
}

fn decode_sysex(template: &[TemplateByte], wire: &[u8]) -> Option<u16> {
    let [0xF0, data @ .., 0xF7] = wire else {
        return None;
    };
    if data.len() != template.len() {
        return None;
    }
    let (mut channel, mut lsb, mut msb) = (None, None, None);
    for (byte, field) in data.iter().copied().zip(template) {
        if byte > 127 {
            return None;
        }
        let target = match field {
            TemplateByte::Literal(expected) if byte == *expected => continue,
            TemplateByte::Literal(_) => return None,
            TemplateByte::Variable(Variable::Channel) if byte < 16 => &mut channel,
            TemplateByte::Variable(Variable::Channel) => return None,
            TemplateByte::Variable(Variable::ValueLsb) => &mut lsb,
            TemplateByte::Variable(Variable::ValueMsb) => &mut msb,
        };
        if target.replace(byte).is_some_and(|old| old != byte) {
            return None;
        }
    }
    Some((u16::from(msb.unwrap_or(0)) << 7) | u16::from(lsb?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn port() -> PortProfile {
        let p = PortProfile::new("desk".into());
        let definition = serde_json::from_value(json!({
            "name": "Desk", "programs": {"7":"Warm Pad"},
            "parameters": {
                "cutoff":{"min":1,"max":125,"message":{"type":"cc","controller":74}},
                "pan":{"min":0,"max":16383,"message":{"type":"nrpn","number":258}},
                "shape":{"min":0,"max":255,"message":{"type":"sysex",
                    "template":[125,"channel",1,"value_msb","value_lsb","value_lsb"]}}
            }
        }))
        .unwrap();
        p.profile
            .set(Some(DeviceProfile::unreviewed(definition).unwrap()))
            .unwrap();
        p
    }

    fn cc(p: &PortProfile, dir: Dir, channel: u8, controller: u8, value: u8) -> Option<Decoded> {
        p.decode(
            dir,
            Observed::Midi(Msg::Control {
                channel,
                controller,
                value,
            }),
            &[],
        )
    }

    #[test]
    fn cc_and_programs_leave_unknown_or_out_of_range_packets_raw() {
        let p = port();
        assert_eq!(
            cc(&p, Dir::In, 2, 74, 84),
            Some(Decoded::Parameter {
                parameter: "cutoff".into(),
                value: 84
            })
        );
        assert_eq!(cc(&p, Dir::Out, 2, 74, 126), None);
        assert_eq!(cc(&p, Dir::Out, 2, 75, 1), None);
        let program = |n| {
            p.decode(
                Dir::In,
                Observed::Midi(Msg::Program {
                    channel: 0,
                    program: n,
                }),
                &[],
            )
        };
        assert_eq!(
            program(7),
            Some(Decoded::Program {
                program: "Warm Pad".into(),
                value: 7
            })
        );
        assert_eq!(program(8), None);
    }

    #[test]
    fn stored_monitor_rows_keep_the_same_raw_data_with_or_without_a_profile() {
        use super::super::monitor::{Filter, Monitor, Tap};
        use std::{sync::Arc, time::Instant};

        let monitor = Monitor::default();
        let msg = Observed::Midi(Msg::Program {
            channel: 4,
            program: 7,
        });
        for profile in [Some(Arc::new(port())), None] {
            monitor.push([Tap {
                at: Instant::now(),
                dir: Dir::In,
                client: 20,
                port: 1,
                msg,
                parameter: None,
                profile,
                sysex: Vec::new(),
            }]);
        }
        let rows = monitor.since(0, &Filter::default(), 10);
        let named = serde_json::to_value(&rows[0]).unwrap();
        let raw = serde_json::to_value(&rows[1]).unwrap();
        assert_eq!(named["msg"], raw["msg"]);
        assert_eq!(named["decoded"], json!({"program":"Warm Pad","value":7}));
        assert!(raw.get("decoded").is_none());
    }

    #[test]
    fn nrpn_cannot_combine_different_ports_channels_or_directions() {
        let p = port();
        let other = port();
        for (c, v) in [(99, 2), (98, 2), (6, 64)] {
            assert_eq!(cc(&p, Dir::In, 3, c, v), None);
        }
        assert_eq!(cc(&p, Dir::Out, 3, 38, 1), None);
        assert_eq!(cc(&p, Dir::In, 4, 38, 1), None);
        assert_eq!(cc(&other, Dir::In, 3, 38, 1), None);
        assert_eq!(
            cc(&p, Dir::In, 3, 38, 1),
            Some(Decoded::Parameter {
                parameter: "pan".into(),
                value: 8193
            })
        );
        cc(&p, Dir::In, 3, 101, 0);
        assert_eq!(cc(&p, Dir::In, 3, 38, 1), None);
    }

    #[test]
    fn sysex_requires_the_whole_frame_and_consistent_fields() {
        let p = port();
        let decode = |bytes: &[u8]| {
            p.decode(
                Dir::In,
                Observed::SysEx {
                    sysex_bytes: bytes.len(),
                },
                bytes,
            )
        };
        assert_eq!(
            decode(&[240, 125, 4, 1, 1, 12, 12, 247]),
            Some(Decoded::Parameter {
                parameter: "shape".into(),
                value: 140
            })
        );
        assert_eq!(decode(&[240, 125, 4, 1, 1, 12, 13, 247]), None);
        assert_eq!(decode(&[240, 125, 4, 1, 1, 12, 12]), None);
        assert_eq!(decode(&[240, 124, 4, 1, 1, 12, 12, 247]), None);
        // The shown start of a longer packet.
        let frame = [240, 125, 4, 1, 1, 12, 12, 247];
        let cut = p.decode(Dir::In, Observed::SysEx { sysex_bytes: 600 }, &frame);
        assert_eq!(cut, None);
    }
}
