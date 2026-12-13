//! The control channel between the app and one helper.
//!
//! A frame is `[json_len: u32 LE][blob_len: u32 LE][json][blob]`.  The JSON
//! is one [`Message`]; the blob carries plugin state so it is never
//! base64-encoded.  Frames are read with exact-length reads and no
//! buffering, so a file descriptor sent right after a frame (see
//! [`send_fd`]) is never swallowed by an over-read.
//!
//! App and helper are built together, so the protocol version must match
//! exactly; there is no negotiation.

use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde::{Deserialize, Serialize};

pub const PROTOCOL: u32 = 3;

/// A helper is foreign code's host: cap what it can make the app allocate.
const MAX_JSON: usize = 16 << 20;
const MAX_BLOB: usize = 256 << 20;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Clap,
    Vst3,
    Lv2,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "req", rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol: u32,
        layout: u32,
    },
    /// `plugin_id` selects one plugin inside a bundle that holds several
    /// (CLAP id, VST3 class id, LV2 URI); empty = the first.
    Load {
        format: Format,
        path: PathBuf,
        plugin_id: String,
    },
    /// Followed on the socket by the chain's memfd (see [`send_fd`]).
    /// `cpu` pins the helper's audio thread: all stages of a chain share one
    /// core, so only the first pays for waking it.
    Activate {
        sample_rate: u32,
        max_frames: u32,
        stage: u8,
        cpu: Option<u16>,
    },
    Deactivate,
    /// Deliver the current native edit prefix without closing its window.
    FlushEditorEdits,
    /// Apply plain parameter values to a running helper outside the mix.
    /// At most one block (MAX_EVENTS), acknowledged after the editor sees them.
    ApplyEditorParameters {
        values: Vec<(u32, f64)>,
    },
    GetParams,
    /// Reply blob = the plugin's state.
    GetState,
    /// A project may keep its last known bytes if the native edit stream lost events.
    GetStateForProject,
    /// Request blob = a state from `GetState`.
    SetState,
    OpenEditor {
        title: String,
        /// Reopening after a project operation must leave keyboard focus with its owner.
        #[serde(default)]
        restored: bool,
    },
    CloseEditor,
    /// Close for a project handoff even when GetStateForProject must use its fallback.
    CloseEditorForProject,
    /// The presets the plugin exposes.
    Presets,
    /// Load one of them by its id.
    LoadPreset {
        id: String,
    },
    Ping,
    Quit,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Ok,
    Loaded(PluginDesc),
    Activated {
        /// Width of the auxiliary audio input. Zero means no sidechain.
        key_channels: u8,
        latency: u32,
        tail: u32,
        realtime: bool,
    },
    Params {
        params: Vec<ParamInfo>,
    },
    State,
    /// Only returned to GetStateForProject. An empty State still means explicitly stateless.
    StateUnavailable,
    EditorOpened {
        width: u32,
        height: u32,
    },
    Presets {
        presets: Vec<Preset>,
    },
    Pong,
    Err {
        message: String,
    },
}

/// Something the helper reports unasked.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "notice", rename_all = "snake_case")]
pub enum Notice {
    /// A parameter was moved in the plugin's own window.
    ParamEdit {
        id: u32,
        edit: Edit,
        /// When the host observed the edit, on the shared monotonic clock.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ns: Option<u64>,
    },
    /// The plugin's parameter list or their values changed wholesale (a
    /// preset was loaded in its window): read them again.
    ParamsChanged,
    LatencyChanged {
        samples: u32,
    },
    StateDirty,
    EditorClosed,
    EditorResized {
        width: u32,
        height: u32,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Edit {
    Begin,
    Value(f64),
    End,
}

/// A sound the plugin ships: one of its factory presets or programs.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Preset {
    /// Stable across runs: what loads it again.
    pub id: String,
    pub name: String,
    pub category: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct PluginDesc {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub is_instrument: bool,
    /// Generates MIDI for a later instrument in the same track.
    #[serde(default)]
    pub is_midi_effect: bool,
    pub has_editor: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct ParamInfo {
    pub id: u32,
    pub name: String,
    /// The plugin's own grouping path, e.g. "Scene A/Osc 1".
    pub group: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    pub unit: String,
    /// 0 = continuous, otherwise the number of steps between `min` and
    /// `max` (so `steps + 1` distinct values).
    pub steps: u32,
    pub automatable: bool,
    /// `value` is only the default the plugin declares, not a value it
    /// reported or was sent. This includes unreadable CLAP parameters and
    /// unreported LV2 properties. Never write it back as the plugin's value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub assumed: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Message {
    Request {
        seq: u32,
        body: Request,
        /// Successful LoadPreset and nonempty SetState return Params from the same
        /// helper turn. Older helpers ignore this flag and return Ok.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        params_after_load: bool,
    },
    Reply {
        seq: u32,
        body: Reply,
    },
    Notice {
        body: Notice,
    },
}

pub fn write_frame<W: Write>(w: &mut W, message: &Message, blob: &[u8]) -> io::Result<()> {
    let json = serde_json::to_vec(message)?;
    if json.len() > MAX_JSON || blob.len() > MAX_BLOB {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame too large",
        ));
    }
    let mut header = [0u8; 8];
    header[..4].copy_from_slice(&(json.len() as u32).to_le_bytes());
    header[4..].copy_from_slice(&(blob.len() as u32).to_le_bytes());
    w.write_all(&header)?;
    w.write_all(&json)?;
    w.write_all(blob)?;
    w.flush()
}

#[test]
fn param_edit_frames_work_with_or_without_a_callback_time() {
    let notice = |at_ns| Message::Notice {
        body: Notice::ParamEdit {
            id: 7,
            edit: Edit::Begin,
            at_ns,
        },
    };
    let mut old = Vec::new();
    write_frame(&mut old, &notice(None), &[]).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&old[8..]).unwrap();
    assert!(json["body"].get("at_ns").is_none());
    assert_eq!(read_frame(&mut old.as_slice()).unwrap().0, notice(None));

    #[derive(Deserialize)]
    #[serde(tag = "notice", rename_all = "snake_case")]
    enum PreviousNotice {
        ParamEdit { id: u32, edit: Edit },
    }

    let mut new = Vec::new();
    write_frame(&mut new, &notice(Some(42)), &[]).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&new[8..]).unwrap();
    let PreviousNotice::ParamEdit { id, edit } =
        serde_json::from_value(json["body"].clone()).unwrap();
    assert_eq!((id, edit), (7, Edit::Begin));
    assert_eq!(read_frame(&mut new.as_slice()).unwrap().0, notice(Some(42)));
}

pub fn read_frame<R: Read>(r: &mut R) -> io::Result<(Message, Vec<u8>)> {
    let mut header = [0u8; 8];
    r.read_exact(&mut header)?;
    let json_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    let blob_len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    if json_len > MAX_JSON || blob_len > MAX_BLOB {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut json = vec![0u8; json_len];
    r.read_exact(&mut json)?;
    let mut blob = vec![0u8; blob_len];
    r.read_exact(&mut blob)?;
    let message =
        serde_json::from_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((message, blob))
}

/// Send one file descriptor (a chain's memfd) with a marker byte.
pub fn send_fd(socket: impl AsFd, fd: BorrowedFd<'_>) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd];
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::Error::other("no room for the descriptor"));
    }
    sendmsg(
        socket,
        &[IoSlice::new(&[0xFD])],
        &mut control,
        SendFlags::empty(),
    )?;
    Ok(())
}

/// Receive the descriptor sent by [`send_fd`].
pub fn recv_fd(socket: impl AsFd) -> io::Result<OwnedFd> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut marker = [0u8; 1];
    let got = recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut marker)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if got.bytes != 1 || marker[0] != 0xFD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a descriptor",
        ));
    }
    control
        .drain()
        .find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
            _ => None,
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no descriptor attached"))
}
