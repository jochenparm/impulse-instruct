//! MIDI routes: from one endpoint to another, through rules.  Messages
//! here are channel messages and the real-time transport, without running
//! status or system exclusive.  What the rules do is in `midi::rules`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One MIDI message.  Channels are 0..=15.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    NoteOn {
        channel: u8,
        key: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        key: u8,
        velocity: u8,
    },
    PolyPressure {
        channel: u8,
        key: u8,
        value: u8,
    },
    Control {
        channel: u8,
        controller: u8,
        value: u8,
    },
    Program {
        channel: u8,
        program: u8,
    },
    ChannelPressure {
        channel: u8,
        value: u8,
    },
    /// -8192..=8191, 0 = centre.
    PitchBend {
        channel: u8,
        value: i16,
    },
    Clock,
    Start,
    Continue,
    Stop,
    /// Sixteenths since the song's start.
    SongPosition {
        sixteenths: u16,
    },
}

/// What a message is, for matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Note-ons and note-offs.
    Note,
    PolyPressure,
    Control,
    Program,
    ChannelPressure,
    PitchBend,
    Clock,
    /// Start, continue and stop.
    Transport,
    SongPosition,
}

pub(crate) fn is_pedal(controller: u8) -> bool {
    matches!(controller, 64 | 66 | 67 | 69)
}

impl Msg {
    /// Sustain, sostenuto, soft and Hold 2 switch at 64; keep the exact live value.
    pub(crate) fn pedal(self) -> Option<(u8, u8, u8)> {
        match self {
            Msg::Control {
                channel,
                controller,
                value,
            } if is_pedal(controller) => Some((channel, controller, value)),
            _ => None,
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Msg::NoteOn { .. } | Msg::NoteOff { .. } => Kind::Note,
            Msg::PolyPressure { .. } => Kind::PolyPressure,
            Msg::Control { .. } => Kind::Control,
            Msg::Program { .. } => Kind::Program,
            Msg::ChannelPressure { .. } => Kind::ChannelPressure,
            Msg::PitchBend { .. } => Kind::PitchBend,
            Msg::Clock => Kind::Clock,
            Msg::Start | Msg::Continue | Msg::Stop => Kind::Transport,
            Msg::SongPosition { .. } => Kind::SongPosition,
        }
    }

    pub fn channel(&self) -> Option<u8> {
        match *self {
            Msg::NoteOn { channel, .. }
            | Msg::NoteOff { channel, .. }
            | Msg::PolyPressure { channel, .. }
            | Msg::Control { channel, .. }
            | Msg::Program { channel, .. }
            | Msg::ChannelPressure { channel, .. }
            | Msg::PitchBend { channel, .. } => Some(channel),
            _ => None,
        }
    }

    /// The same message on `channel` (system messages have none).
    pub fn on_channel(self, to: u8) -> Msg {
        let to = to & 0x0F;
        match self {
            Msg::NoteOn { key, velocity, .. } => Msg::NoteOn {
                channel: to,
                key,
                velocity,
            },
            Msg::NoteOff { key, velocity, .. } => Msg::NoteOff {
                channel: to,
                key,
                velocity,
            },
            Msg::PolyPressure { key, value, .. } => Msg::PolyPressure {
                channel: to,
                key,
                value,
            },
            Msg::Control {
                controller, value, ..
            } => Msg::Control {
                channel: to,
                controller,
                value,
            },
            Msg::Program { program, .. } => Msg::Program {
                channel: to,
                program,
            },
            Msg::ChannelPressure { value, .. } => Msg::ChannelPressure { channel: to, value },
            Msg::PitchBend { value, .. } => Msg::PitchBend { channel: to, value },
            other => other,
        }
    }

    /// The key of a note or poly pressure.
    pub fn key(&self) -> Option<u8> {
        match *self {
            Msg::NoteOn { key, .. } | Msg::NoteOff { key, .. } | Msg::PolyPressure { key, .. } => {
                Some(key)
            }
            _ => None,
        }
    }

    /// The message's 7-bit amount: velocity, pressure, controller value or
    /// program; a pitch bend scaled to 0..=127.
    pub fn amount(&self) -> Option<u8> {
        match *self {
            Msg::NoteOn { velocity, .. } | Msg::NoteOff { velocity, .. } => Some(velocity),
            Msg::PolyPressure { value, .. }
            | Msg::Control { value, .. }
            | Msg::ChannelPressure { value, .. } => Some(value),
            Msg::Program { program, .. } => Some(program),
            Msg::PitchBend { value, .. } => Some(((i32::from(value) + 8192) >> 7) as u8),
            _ => None,
        }
    }

    /// The bytes on the wire: up to three, and how many.
    pub fn to_bytes(&self) -> ([u8; 3], usize) {
        let status = |high: u8, channel: u8| high | (channel & 0x0F);
        match *self {
            Msg::NoteOn {
                channel,
                key,
                velocity,
            } => ([status(0x90, channel), key & 0x7F, velocity & 0x7F], 3),
            Msg::NoteOff {
                channel,
                key,
                velocity,
            } => ([status(0x80, channel), key & 0x7F, velocity & 0x7F], 3),
            Msg::PolyPressure {
                channel,
                key,
                value,
            } => ([status(0xA0, channel), key & 0x7F, value & 0x7F], 3),
            Msg::Control {
                channel,
                controller,
                value,
            } => ([status(0xB0, channel), controller & 0x7F, value & 0x7F], 3),
            Msg::Program { channel, program } => ([status(0xC0, channel), program & 0x7F, 0], 2),
            Msg::ChannelPressure { channel, value } => {
                ([status(0xD0, channel), value & 0x7F, 0], 2)
            }
            Msg::PitchBend { channel, value } => {
                let raw = (i32::from(value) + 8192).clamp(0, 16383) as u16;
                (
                    [status(0xE0, channel), (raw & 0x7F) as u8, (raw >> 7) as u8],
                    3,
                )
            }
            Msg::SongPosition { sixteenths } => {
                let raw = sixteenths & 0x3FFF;
                ([0xF2, (raw & 0x7F) as u8, (raw >> 7) as u8], 3)
            }
            Msg::Clock => ([0xF8, 0, 0], 1),
            Msg::Start => ([0xFA, 0, 0], 1),
            Msg::Continue => ([0xFB, 0, 0], 1),
            Msg::Stop => ([0xFC, 0, 0], 1),
        }
    }

    /// The message these bytes start with; a note-on with velocity 0 is a
    /// note-off.  `None` for anything else (system exclusive among it).
    pub fn from_bytes(bytes: &[u8]) -> Option<Msg> {
        let (&status, data) = bytes.split_first()?;
        let byte = |i: usize| data.get(i).copied().filter(|b| b & 0x80 == 0);
        let channel = status & 0x0F;
        Some(match status & 0xF0 {
            0x80 => Msg::NoteOff {
                channel,
                key: byte(0)?,
                velocity: byte(1)?,
            },
            0x90 => match (byte(0)?, byte(1)?) {
                (key, 0) => Msg::NoteOff {
                    channel,
                    key,
                    velocity: 0,
                },
                (key, velocity) => Msg::NoteOn {
                    channel,
                    key,
                    velocity,
                },
            },
            0xA0 => Msg::PolyPressure {
                channel,
                key: byte(0)?,
                value: byte(1)?,
            },
            0xB0 => Msg::Control {
                channel,
                controller: byte(0)?,
                value: byte(1)?,
            },
            0xC0 => Msg::Program {
                channel,
                program: byte(0)?,
            },
            0xD0 => Msg::ChannelPressure {
                channel,
                value: byte(0)?,
            },
            0xE0 => {
                let raw = u16::from(byte(0)?) | (u16::from(byte(1)?) << 7);
                Msg::PitchBend {
                    channel,
                    value: raw as i16 - 8192,
                }
            }
            _ => match status {
                0xF2 => Msg::SongPosition {
                    sixteenths: u16::from(byte(0)?) | (u16::from(byte(1)?) << 7),
                },
                0xF8 => Msg::Clock,
                0xFA => Msg::Start,
                0xFB => Msg::Continue,
                0xFC => Msg::Stop,
                _ => return None,
            },
        })
    }
}

/// Both ends of a range of 7-bit values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Range {
    pub lo: u8,
    pub hi: u8,
}

impl Range {
    pub fn contains(&self, value: u8) -> bool {
        self.lo <= value && value <= self.hi
    }
}

/// Which messages a rule applies to; an empty match takes every message.
/// A message without the field a test asks about (a controller has no
/// key) does not match it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Match {
    /// Channels 0..=15.
    pub channels: Option<Vec<u8>>,
    pub kinds: Option<Vec<Kind>>,
    /// Keys of notes and poly pressure.
    pub keys: Option<Range>,
    /// Velocities of note-ons.
    pub velocities: Option<Range>,
    /// Controller numbers.
    pub controllers: Option<Range>,
}

impl Match {
    pub fn matches(&self, msg: &Msg) -> bool {
        let channel = match (&self.channels, msg.channel()) {
            (None, _) => true,
            (Some(channels), Some(channel)) => channels.contains(&channel),
            (Some(_), None) => false,
        };
        let velocity = match msg {
            Msg::NoteOn { velocity, .. } => Some(*velocity),
            _ => None,
        };
        let controller = match msg {
            Msg::Control { controller, .. } => Some(*controller),
            _ => None,
        };
        let within = |range: &Option<Range>, value: Option<u8>| {
            range.is_none_or(|r| value.is_some_and(|v| r.contains(v)))
        };
        channel
            && self.kinds.as_ref().is_none_or(|k| k.contains(&msg.kind()))
            && within(&self.keys, msg.key())
            && within(&self.velocities, velocity)
            && within(&self.controllers, controller)
    }
}

/// What a rule does to each message it matches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Let it through no further.
    Drop,
    /// Move it to channel 0..=15.
    Channel { channel: u8 },
    /// Shift notes and poly pressure; a key pushed past 0..=127 is dropped.
    Transpose { semitones: i8 },
    /// Turn one key into another (a drum map).
    MapNote { from: u8, to: u8 },
    /// Spread note-on velocities over `min..=max` along a curve: `gamma`
    /// 1 is a straight line, less than 1 louder, more than 1 softer.
    Velocity { min: u8, max: u8, gamma: f32 },
    /// Send the message's amount (velocity, value, pressure, program) as
    /// this controller; a note-off sends 0.
    ToControl { controller: u8 },
    /// Turn a controller, pressure, program or bend into this key: a
    /// note-on with its amount as velocity, or a note-off at 0.
    ToNote { key: u8 },
    /// Turn a controller or pressure into a pitch bend (64 is centre).
    ToPitchBend,
    /// Turn a note-on (its key) or a controller (its value) into a program
    /// change.
    ToProgram,
    /// Send the message's amount as a 14-bit NRPN: controllers 99, 98, 6
    /// and 38.
    ToNrpn { parameter: u16 },
    /// Send this message as well.
    Emit { message: Msg },
}

/// When `when` matches a message, `then` happens to it, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rule {
    pub when: Match,
    pub then: Vec<Action>,
}

/// Where MIDI comes from or goes to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Endpoint {
    /// An ALSA sequencer port: "client:port", a client name alone, or
    /// numbers like "20:0".
    Port { name: String },
    /// A port of Kapellmeister's own, which other programs connect to.
    Virtual { name: String },
    /// A track's instrument, which plays what arrives (as a destination
    /// only).
    Track { track: crate::model::TrackId },
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Endpoint::Port { name } => write!(f, "port \"{name}\""),
            Endpoint::Virtual { name } => write!(f, "virtual port \"{name}\""),
            Endpoint::Track { track } => write!(f, "{track}"),
        }
    }
}

impl Endpoint {
    /// A short name to show: the port's, or "track N".
    pub fn label(&self) -> String {
        match self {
            Endpoint::Port { name } | Endpoint::Virtual { name } => name.clone(),
            Endpoint::Track { track } => format!("track {}", track.0),
        }
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct RouteId(pub u32);

impl std::fmt::Display for RouteId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "route {}", self.0)
    }
}

/// MIDI from one endpoint to another, through rules, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Route {
    #[serde(default)]
    pub id: RouteId,
    pub from: Endpoint,
    pub to: Endpoint,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default = "on")]
    pub enabled: bool,
}

fn on() -> bool {
    true
}

/// Longest endpoint name: ALSA's own limit for client and port names.
pub const MAX_NAME: usize = 64;

fn check_7bit(what: &str, value: u8) -> Result<(), String> {
    if value > 127 {
        return Err(format!("{what} {value} is outside 0..=127"));
    }
    Ok(())
}

fn check_channel(channel: u8) -> Result<(), String> {
    if channel > 15 {
        return Err(format!("channel {channel} is outside 0..=15"));
    }
    Ok(())
}

impl Msg {
    /// Whether every field is in range: channels 0..=15, data 0..=127,
    /// bends -8192..=8191, positions 0..=16383.
    pub fn check(&self) -> Result<(), String> {
        if let Some(channel) = self.channel() {
            check_channel(channel)?;
        }
        match *self {
            Msg::NoteOn { key, velocity, .. } | Msg::NoteOff { key, velocity, .. } => {
                check_7bit("key", key)?;
                check_7bit("velocity", velocity)
            }
            Msg::PolyPressure { key, value, .. } => {
                check_7bit("key", key)?;
                check_7bit("pressure", value)
            }
            Msg::Control {
                controller, value, ..
            } => {
                check_7bit("controller", controller)?;
                check_7bit("value", value)
            }
            Msg::Program { program, .. } => check_7bit("program", program),
            Msg::ChannelPressure { value, .. } => check_7bit("pressure", value),
            Msg::PitchBend { value, .. } if !(-8192..=8191).contains(&value) => {
                Err(format!("pitch bend {value} is outside -8192..=8191"))
            }
            Msg::SongPosition { sixteenths } if sixteenths > 0x3FFF => {
                Err(format!("song position {sixteenths} is outside 0..=16383"))
            }
            _ => Ok(()),
        }
    }
}

impl Range {
    fn check(&self, what: &str) -> Result<(), String> {
        check_7bit(what, self.hi)?;
        if self.lo > self.hi {
            return Err(format!("{what} range {}..={} is empty", self.lo, self.hi));
        }
        Ok(())
    }
}

impl Match {
    pub fn check(&self) -> Result<(), String> {
        for &channel in self.channels.iter().flatten() {
            check_channel(channel)?;
        }
        let ranges = [
            ("key", &self.keys),
            ("velocity", &self.velocities),
            ("controller", &self.controllers),
        ];
        for (what, range) in ranges {
            if let Some(range) = range {
                range.check(what)?;
            }
        }
        Ok(())
    }
}

impl Action {
    pub fn check(&self) -> Result<(), String> {
        match *self {
            Action::Channel { channel } => check_channel(channel),
            Action::MapNote { from, to } => {
                check_7bit("key", from)?;
                check_7bit("key", to)
            }
            Action::Velocity { min, max, gamma } => {
                check_7bit("velocity", max)?;
                if min > max {
                    return Err(format!("velocity range {min}..={max} is empty"));
                }
                if !(gamma.is_finite() && gamma > 0.0) {
                    return Err(format!("velocity curve {gamma} is not a positive number"));
                }
                Ok(())
            }
            Action::ToControl { controller } => check_7bit("controller", controller),
            Action::ToNote { key } => check_7bit("key", key),
            Action::ToNrpn { parameter } if parameter > 0x3FFF => {
                Err(format!("NRPN parameter {parameter} is outside 0..=16383"))
            }
            Action::Emit { message } => message.check(),
            _ => Ok(()),
        }
    }
}

impl Route {
    /// Whether the route can run: named endpoints that differ, and rules
    /// whose numbers are in range.
    pub fn check(&self) -> Result<(), String> {
        for end in [&self.from, &self.to] {
            let (Endpoint::Port { name } | Endpoint::Virtual { name }) = end else {
                continue;
            };
            if name.trim().is_empty() || name.len() > MAX_NAME {
                return Err(format!(
                    "an endpoint needs a name of 1 to {MAX_NAME} bytes, not \"{name}\""
                ));
            }
        }
        if let Endpoint::Track { track } = self.from {
            return Err(format!(
                "{track} cannot send MIDI into a route, only take it"
            ));
        }
        if self.from == self.to {
            return Err(format!("{} cannot be routed to itself", self.from));
        }
        for rule in &self.rules {
            rule.when.check()?;
            for action in &rule.then {
                action.check()?;
            }
        }
        Ok(())
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct BindingId(pub u32);

impl std::fmt::Display for BindingId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "binding {}", self.0)
    }
}

/// A controller that rides a plugin parameter: what `when` matches from
/// `from` sets parameter `target` of `track`'s instrument or insert, its
/// 0..=127 amount spread over the parameter's range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Binding {
    pub id: BindingId,
    pub from: Endpoint,
    pub when: Match,
    pub track: crate::model::TrackId,
    pub target: crate::model::ParamTarget,
}

impl Binding {
    pub fn check(&self) -> Result<(), String> {
        match &self.from {
            Endpoint::Track { .. } => {
                return Err("a binding takes its controller from a port".into());
            }
            Endpoint::Port { name } | Endpoint::Virtual { name } => {
                if name.trim().is_empty() || name.len() > MAX_NAME {
                    return Err(format!(
                        "an endpoint needs a name of 1 to {MAX_NAME} bytes, not \"{name}\""
                    ));
                }
            }
        }
        self.when.check()
    }
}
