//! LV2 hosting: the main-thread half of a plugin.
//!
//! `livi` instantiates and runs the plugin and owns its URID table.  The
//! plugin gets livi's features: `urid:map` and `urid:unmap`, `options` (only
//! the minimum and maximum block length), `bufsz:boundedBlockLength` and
//! `worker:schedule` (served by a thread that looks for work ten times a
//! second).  What livi has no room for goes through lilv directly: parameter
//! metadata (`patch:writable` properties as well as control ports), saving
//! state while audio runs, and the X11 editor (see [`ui`]).
//!
//! The instance is created on first need and then kept: at the sample rate
//! of the first `activate`, or at [`DEFAULT_RATE`] if state or the editor is
//! wanted before that.  A later `activate` with other settings replaces the
//! instance and carries its state over.

mod audio;
mod presets;
mod ui;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::{CStr, CString, c_char, c_void};
use std::os::fd::RawFd;
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use km_ipc::shm::{MAX_EVENTS, MAX_FRAMES};
use km_ipc::wire::{Edit, Notice, ParamInfo, PluginDesc, Preset};
use livi::event::LV2AtomSequence;
use livi::lilv::{self, node::Node};
use livi::{FeaturesBuilder, PortType};
use lv2_sys as sys;
use rtrb::{Consumer, Producer, RingBuffer};

use self::audio::{Audio, Kind, Lv2Processor, Shared, Target, Urids};
use crate::backend::{Activated, Backend, Host, Processor, TimerRequest};

const URID_MAP: &CStr = c"http://lv2plug.in/ns/ext/urid#map";
const URID_UNMAP: &CStr = c"http://lv2plug.in/ns/ext/urid#unmap";
const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const CORE: &str = "http://lv2plug.in/ns/lv2core#";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const PG_GROUP: &str = "http://lv2plug.in/ns/ext/port-groups#group";
const UNITS_UNIT: &str = "http://lv2plug.in/ns/extensions/units#unit";

/// The rate of an instance made before the app said which it wants.
const DEFAULT_RATE: f64 = 48_000.0;
/// The id of the main-loop timer behind the editor's idle interface.
const IDLE_TIMER: u32 = 1;
/// Bytes of an atom port's buffer unless the plugin asks for more: a block
/// of `MAX_EVENTS` parameter changes (a 72-byte `patch:Set` event each),
/// short MIDI atoms from the preceding effect and path resets, and the transport.
const SEQUENCE_BYTES: usize =
    MAX_EVENTS * 72 + (crate::midi_input::MAX_INPUT_EVENTS - MAX_EVENTS) * 24 + 1024;
/// Starts a line of saved state that holds a property's URI and value.
const VALUE_LINE: &str = "# kapellmeister:value ";
/// Bytes of the rings to the main thread and to the audio thread.
const TO_MAIN_BYTES: usize = 256 << 10;
const TO_AUDIO_BYTES: usize = 64 << 10;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `urid:map` and `urid:unmap` as the C structs the editor and lilv's state
/// functions take, on top of the instance's own table (livi keeps the
/// structs it gives the plugin to itself).  Boxed, so the structs stay put.
pub struct UridHost {
    table: Arc<UridTable>,
    pub map: sys::LV2_URID_Map,
    pub unmap: sys::LV2_URID_Unmap,
}

struct UridTable {
    features: Arc<livi::Features>,
    /// `unmap` hands out C strings that must stay valid; livi returns `&str`.
    names: Mutex<HashMap<u32, CString>>,
}

impl UridHost {
    fn new(features: Arc<livi::Features>) -> Box<UridHost> {
        let table = Arc::new(UridTable {
            features,
            names: Mutex::default(),
        });
        let handle = Arc::as_ptr(&table).cast_mut().cast::<c_void>();
        Box::new(UridHost {
            table,
            map: sys::LV2_URID_Map {
                handle,
                map: Some(urid_map),
            },
            unmap: sys::LV2_URID_Unmap {
                handle,
                unmap: Some(urid_unmap),
            },
        })
    }

    pub fn map_uri(&self, uri: &CStr) -> u32 {
        self.table.features.urid(uri)
    }
}

unsafe extern "C" fn urid_map(handle: *mut c_void, uri: *const c_char) -> u32 {
    // SAFETY: `handle` is the `UridTable` of the `UridHost` this function
    // was taken from, which the host keeps alive; whoever was given the
    // host's structs is gone before the host is.  `uri` is a C string
    // (urid.h).
    let (table, uri) = unsafe { (&*handle.cast::<UridTable>(), CStr::from_ptr(uri)) };
    table.features.urid(uri)
}

unsafe extern "C" fn urid_unmap(handle: *mut c_void, urid: u32) -> *const c_char {
    // SAFETY: as in `urid_map`.
    let table = unsafe { &*handle.cast::<UridTable>() };
    let name = match lock(&table.names).entry(urid) {
        Entry::Occupied(known) => known.into_mut().as_ptr(),
        Entry::Vacant(unknown) => {
            let name = table.features.uri(urid).and_then(|s| CString::new(s).ok());
            let Some(name) = name else {
                return ptr::null();
            };
            unknown.insert(name).as_ptr()
        }
    };
    // The string's own heap buffer stays put until the table is dropped.
    name
}

struct Param {
    /// `value` is unused here: the current values are in `Main`.
    info: ParamInfo,
    target: Target<CString>,
}

/// What the plugin's data says about its ports.
struct Ports {
    /// Atom ports as (port index, buffer bytes), in port order: the order
    /// livi takes their buffers in.
    atom_in: Vec<(u32, usize)>,
    atom_out: Vec<(u32, usize)>,
    /// Which of `atom_in` takes MIDI, `patch:Set` and the transport.
    midi: Option<usize>,
    midi_out: Option<usize>,
    patch: Option<usize>,
    time: Option<usize>,
    latency: Option<usize>,
    inputs: Vec<audio::Input>,
    key_channels: usize,
    audio_out: usize,
    control_out: usize,
    main_channels: usize,
    /// Every control input as (symbol, port index, default): what lilv
    /// saves by name next to the plugin's own state.
    control_in: Vec<(CString, usize, f32)>,
}

/// The audio thread's end of the wires, as the main thread holds it.
struct Link {
    shared: Arc<Shared>,
    to_audio: Producer<u8>,
}

/// Main-thread state the editor's callbacks reach too, through the
/// controller pointer the editor is given.  Never held locked across a call
/// into the editor, which may call back.
pub struct Main {
    /// Current parameter values, by id, as far as the host can know them:
    /// what it sent and what the plugin reported.
    values: Vec<f64>,
    /// Which of `values` are only the declared default: a property the
    /// plugin has not reported and the host has not sent.
    assumed: Vec<bool>,
    notices: Vec<Notice>,
    /// The size the editor asked its window to have.
    pub resize: Option<(u32, u32)>,
    link: Option<Link>,
}

impl Main {
    fn set(&mut self, id: u32, value: f64, edited: bool) {
        let Some(slot) = self.values.get_mut(id as usize) else {
            return;
        };
        // Only a change is news: a JUCE plugin repeats its bypass value
        // with every block.
        if edited && *slot != value {
            let edit = Edit::Value(value);
            self.notices.push(Notice::ParamEdit {
                id,
                edit,
                at_ns: Some(km_ipc::handover::now_ns()),
            });
        }
        *slot = value;
        if let Some(assumed) = self.assumed.get_mut(id as usize) {
            *assumed = false;
        }
    }

    fn param_of(&self, port: u32) -> Option<u32> {
        let ports = &self.link.as_ref()?.shared.port_param;
        ports.get(port as usize).copied().flatten()
    }

    /// A control input now has `value`; `edited` if the plugin's side set it.
    fn port(&mut self, port: u32, value: f32, edited: bool) {
        if let Some(id) = self.param_of(port) {
            self.set(id, f64::from(value), edited);
        }
    }

    /// An atom went through an atom port; a `patch:Set` among them carries
    /// a parameter's value.
    fn atom(&mut self, atom: &[u8], edited: bool) {
        let changed = self
            .link
            .as_ref()
            .is_some_and(|link| edited && audio::is_state_changed(atom, &link.shared.urid));
        if changed && !self.notices.contains(&Notice::ParamsChanged) {
            self.notices.push(Notice::ParamsChanged);
        }
        let found = self.link.as_ref().and_then(|link| {
            let s = &link.shared;
            let (property, value) = audio::patch_set(atom, &s.urid)?;
            let at = s.by_urid.binary_search_by_key(&property, |p| p.0).ok()?;
            Some((s.by_urid[at].1, value))
        });
        if let Some((id, value)) = found {
            self.set(id, value, edited);
        }
    }

    /// The editor's write function: a float for a control port (protocol
    /// 0) or an atom for an atom port, on its way to the plugin.
    fn ui_wrote(&mut self, port: u32, protocol: u32, data: &[u8]) {
        let Some(event_transfer) = self.link.as_ref().map(|l| l.shared.urid.event_transfer) else {
            return;
        };
        if protocol == 0
            && let Ok(bytes) = data.try_into()
        {
            self.port(port, f32::from_ne_bytes(bytes), true);
        } else if protocol == event_transfer {
            self.atom(data, true);
        } else {
            // A protocol this host does not speak is ignored, as ui.h asks.
            return;
        }
        if let Some(link) = &mut self.link {
            audio::send(&mut link.to_audio, port, &[data]);
        }
    }

    /// `ui:touch`: the user grabbed or released a control.
    fn touch(&mut self, port: u32, grabbed: bool) {
        if let Some(id) = self.param_of(port) {
            let edit = if grabbed { Edit::Begin } else { Edit::End };
            self.notices.push(Notice::ParamEdit {
                id,
                edit,
                at_ns: Some(km_ipc::handover::now_ns()),
            });
        }
    }
}

/// One plugin instance, as the main thread holds it.
struct Live {
    /// Dropped before the instance it shows.
    editor: Option<ui::Editor>,
    shared: Arc<Shared>,
    urid: Box<UridHost>,
    from_audio: Consumer<u8>,
    /// Holds one frame from `from_audio`; as large as that ring.
    scratch: Vec<u8>,
    /// The instance's `LV2_Handle` and `LV2_Descriptor`, for saving state
    /// and for the editor.  Valid while `shared`, which owns the instance,
    /// lives.
    handle: *mut c_void,
    descriptor: *const c_void,
    rate: f64,
    max_frames: u32,
    /// As last reported by the plugin; `None` before its first block.
    latency: Option<u32>,
}

pub struct Lv2Backend {
    // Field order is drop order: the editor and the instance (which dies
    // with the last `Arc<Shared>`, held by `live` and `main`) go before the
    // world they came from.
    live: Option<Live>,
    main: Box<Mutex<Main>>,
    add_timers: Vec<TimerRequest>,
    remove_timers: Vec<u32>,
    /// The editor closed itself; the main loop drops its window next.
    editor_closed: bool,
    desc: PluginDesc,
    params: Vec<Param>,
    ports: Ports,
    ui: Result<ui::Source, String>,
    plugin: livi::Plugin,
    world: livi::World,
    preset_world: Option<livi::World>,
}

fn text(node: Option<Node>) -> String {
    node.and_then(|n| n.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn number(node: Option<Node>) -> Option<f64> {
    let node = node?;
    let float = node.as_float().map(f64::from);
    let int = || node.as_int().map(f64::from);
    float
        .or_else(int)
        .or_else(|| node.as_bool().map(|b| f64::from(u8::from(b))))
}

/// A world holding only the bundle at `path`.  Only this bundle is loaded,
/// not the whole LV2 path: a plugin's own data says all a host must know,
/// and scanning every installed bundle would make each load as slow as the
/// user's collection is large.
fn bundle_world(path: &Path) -> Result<livi::World, String> {
    let dir = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = dir.to_str().ok_or("the bundle path is not UTF-8")?;
    // lilv wants the bundle as a file URI ending in a slash; let it do the
    // escaping.
    let bundle = lilv::World::new().new_file_uri(None, &format!("{dir}/"));
    Ok(livi::World::with_load_bundle(
        bundle.as_uri().ok_or("not a file URI")?,
    ))
}

/// The URIs of every plugin in the bundle at `path` this host can run.
pub fn ids(path: &Path) -> Result<Vec<String>, String> {
    Ok(bundle_world(path)?
        .iter_plugins()
        .map(|p| p.uri())
        .collect())
}

pub fn load(path: &Path, plugin_id: &str) -> Result<Box<dyn Backend>, String> {
    let world = bundle_world(path)?;
    let wanted = |uri: &str| plugin_id.is_empty() || uri == plugin_id;
    let Some(plugin) = world.iter_plugins().find(|p| wanted(&p.uri())) else {
        // livi leaves out plugins it cannot host; say so.
        let all = world.raw().plugins();
        let found = all.iter().find(|p| p.uri().as_uri().is_some_and(wanted));
        return Err(match found {
            Some(p) => format!(
                "LV2 plugin {} is not supported: it requires {:?}, or has ports that are not \
                 audio, control or atom sequences",
                p.uri().as_uri().unwrap_or_default(),
                p.required_features()
            ),
            None => format!("no LV2 plugin {plugin_id:?} in {}", path.display()),
        });
    };
    let counts = *plugin.port_counts();
    if counts.cv_inputs + counts.cv_outputs > 0 {
        return Err("LV2 plugins with CV ports are not supported".into());
    }

    let (lw, raw) = (world.raw(), plugin.raw());
    let n = |uri: &str| lw.new_uri(uri);
    let core = |name: &str| n(&format!("{CORE}{name}"));
    let get = |subject: &Node, predicate: &str| lw.get(Some(subject), Some(&n(predicate)), None);
    // "Outer/Inner" from a port group and the groups it sits in.
    let group_path = |mut group: Option<Node>| {
        let mut names = Vec::new();
        // Real nesting is shallow; the bound stops a group that contains itself.
        while let Some(g) = group.take().filter(|_| names.len() < 8) {
            names.push(text(
                get(&g, &format!("{CORE}name")).or_else(|| get(&g, RDFS_LABEL)),
            ));
            group = get(&g, "http://lv2plug.in/ns/ext/port-groups#subGroupOf");
        }
        names.reverse();
        names.join("/")
    };
    // The unit's symbol ("Hz") comes from the units vocabulary, which sits in
    // a specification bundle that is not loaded; without it the unit's own
    // name ("hz") has to do.
    let unit = |unit: Option<Node>| match unit {
        Some(unit) => match get(&unit, "http://lv2plug.in/ns/extensions/units#symbol") {
            Some(symbol) => text(Some(symbol)),
            None => text(Some(unit)).rsplit('#').next().unwrap_or("").to_owned(),
        },
        None => String::new(),
    };

    let mut params = Vec::new();
    for port in plugin.ports_with_type(PortType::ControlInput) {
        let Some(lilv_port) = raw.port_by_index(port.index.0) else {
            continue;
        };
        let has = |property: &str| lilv_port.has_property(&core(property));
        // Ports the plugin hides from generic interfaces are the host's own
        // business (JUCE: "enabled" and "free wheeling"); they keep their
        // defaults.
        if lilv_port.has_property(&n("http://lv2plug.in/ns/ext/port-props#notOnGUI")) {
            continue;
        }
        let min = f64::from(port.min_value.unwrap_or(0.0));
        let max = f64::from(port.max_value.unwrap_or(1.0));
        // Steps between values, so a switch has one.
        let steps = if has("toggled") {
            1
        } else if has("enumeration") {
            // Counted as plain values: lilv's own scale point list aborts on
            // a point without a value.
            (lilv_port.value(&core("scalePoint")).count() as u32).saturating_sub(1)
        } else if has("integer") {
            (max - min) as u32
        } else {
            0
        };
        params.push(Param {
            info: ParamInfo {
                id: params.len() as u32,
                name: port.name,
                group: group_path(lilv_port.get(&n(PG_GROUP))),
                min,
                max,
                default: f64::from(port.default_value),
                value: 0.0,
                unit: unit(lilv_port.get(&n(UNITS_UNIT))),
                steps,
                automatable: true,
                // What `params` reports; the template knows nothing yet.
                assumed: false,
            },
            target: Target::Port(port.index.0),
        });
    }
    // lilv hands these out sorted by URI, not in the order of the plugin's
    // data, so the ids are stable from run to run.
    let writable = raw.value(&n("http://lv2plug.in/ns/ext/patch#writable"));
    for property in writable.iter() {
        let range = get(&property, "http://www.w3.org/2000/01/rdf-schema#range");
        let range = range.as_ref().and_then(Node::as_uri);
        let kind = match range.and_then(|r| r.strip_prefix(ATOM)) {
            Some("Float") => Kind::Float,
            Some("Double") => Kind::Double,
            Some("Int") => Kind::Int,
            Some("Long") => Kind::Long,
            Some("Bool") => Kind::Bool,
            // Paths and strings are not values a sequencer can automate.
            _ => continue,
        };
        let Some(uri) = property.as_uri().and_then(|u| CString::new(u).ok()) else {
            continue;
        };
        let bound = |name: &str| number(get(&property, &format!("{CORE}{name}")));
        let (min, max) = (
            bound("minimum").unwrap_or(0.0),
            bound("maximum").unwrap_or(1.0),
        );
        params.push(Param {
            info: ParamInfo {
                id: params.len() as u32,
                name: text(get(&property, RDFS_LABEL)),
                group: group_path(get(&property, PG_GROUP)),
                min,
                max,
                default: bound("default").unwrap_or(min),
                value: 0.0,
                unit: unit(get(&property, UNITS_UNIT)),
                steps: match kind {
                    Kind::Bool => 1,
                    Kind::Int | Kind::Long => (max - min) as u32,
                    Kind::Float | Kind::Double => 0,
                },
                automatable: true,
                // What `params` reports; the template knows nothing yet.
                assumed: false,
            },
            target: Target::Property(uri, kind),
        });
    }

    let atom_ports = |kind: PortType| -> Vec<(u32, usize)> {
        let ports = plugin.ports_with_type(kind).map(|p| {
            let minimum = raw
                .port_by_index(p.index.0)
                .and_then(|port| port.get(&n("http://lv2plug.in/ns/ext/resize-port#minimumSize")))
                .and_then(|size| size.as_int());
            let bytes = usize::try_from(minimum.unwrap_or(0)).unwrap_or(0);
            (p.index.0 as u32, bytes.max(SEQUENCE_BYTES))
        });
        ports.collect()
    };
    let atom_in = atom_ports(PortType::AtomSequenceInput);
    let atom_out = atom_ports(PortType::AtomSequenceOutput);
    let supports = |ports: &[(u32, usize)], what: &str| {
        let supports = |port: lilv::port::Port| port.supports_event(&n(what));
        ports
            .iter()
            .position(|&(i, _)| raw.port_by_index(i as usize).is_some_and(supports))
    };
    let takes = |what| supports(&atom_in, what);
    let midi_event = "http://lv2plug.in/ns/ext/midi#MidiEvent";
    let midi = takes(midi_event);
    let midi_out = supports(&atom_out, midi_event);
    let is_midi_effect = counts.audio_outputs == 0 && midi.is_some() && midi_out.is_some();
    let me = raw.uri();
    let rdf_type = n("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let is_instrument = !is_midi_effect
        && (counts.audio_inputs == 0
            || lw.ask(Some(&me), Some(&rdf_type), Some(&core("InstrumentPlugin"))));
    // Port order can interleave the main and auxiliary channels. Both
    // individual ports and complete LV2 port groups can designate a key.
    let mut inputs = vec![audio::Input::Silent; counts.audio_inputs];
    let mut main = Vec::new();
    let mut key = Vec::new();
    if !is_instrument && !is_midi_effect {
        let side = "http://lv2plug.in/ns/ext/port-groups#sideChainOf";
        for (i, p) in plugin.ports_with_type(PortType::AudioInput).enumerate() {
            let Some(port) = raw.port_by_index(p.index.0) else {
                continue;
            };
            let channels = if port.has_property(&core("isSideChain"))
                || port.get(&n(side)).is_some()
                || port.get(&n(PG_GROUP)).and_then(|g| get(&g, side)).is_some()
            {
                &mut key
            } else {
                &mut main
            };
            if channels.len() < 2 {
                let position = match port
                    .get(&core("designation"))
                    .as_ref()
                    .and_then(|p| p.as_uri())
                {
                    Some("http://lv2plug.in/ns/ext/port-groups#left") => 0,
                    Some("http://lv2plug.in/ns/ext/port-groups#right") => 2,
                    _ => 1,
                };
                channels.push((position, i));
            }
        }
    }
    // Preserve port order unless a left or right designation says otherwise.
    let mut assign = |channels: &mut [(u8, usize)], input: fn(usize) -> audio::Input| {
        channels.sort_by_key(|&(position, _)| position);
        for (channel, &(_, i)) in channels.iter().enumerate() {
            inputs[i] = input(channel);
        }
    };
    assign(&mut main, audio::Input::Main);
    assign(&mut key, audio::Input::Key);
    let ports = Ports {
        midi,
        midi_out,
        patch: takes("http://lv2plug.in/ns/ext/patch#Message"),
        time: takes("http://lv2plug.in/ns/ext/time#Position"),
        atom_out,
        atom_in,
        latency: raw.latency_port_index(),
        inputs,
        key_channels: key.len(),
        main_channels: main.len(),
        audio_out: counts.audio_outputs,
        control_out: counts.control_outputs,
        control_in: plugin
            .ports_with_type(PortType::ControlInput)
            .map(|p| {
                let symbol = CString::new(p.symbol).unwrap_or_default();
                (symbol, p.index.0, p.default_value)
            })
            .collect(),
    };
    let ui = ui::find(lw, raw);
    let vendor = raw.author_name().or_else(|| {
        let project = raw.project()?;
        get(&project, "http://usefulinc.com/ns/doap#name")
    });
    let desc = PluginDesc {
        id: plugin.uri(),
        name: plugin.name(),
        vendor: text(vendor),
        version: String::new(),
        is_instrument,
        is_midi_effect,
        has_editor: ui.is_ok(),
    };
    let main = Main {
        values: params.iter().map(|p| p.info.default).collect(),
        // A control port holds what the host wrote into it; a property is
        // the plugin's until it says.
        assumed: params
            .iter()
            .map(|p| matches!(p.target, Target::Property(..)))
            .collect(),
        notices: Vec::new(),
        resize: None,
        link: None,
    };
    Ok(Box::new(Lv2Backend {
        live: None,
        main: Box::new(Mutex::new(main)),
        add_timers: Vec::new(),
        remove_timers: Vec::new(),
        editor_closed: false,
        desc,
        params,
        ports,
        ui,
        plugin,
        world,
        preset_world: None,
    }))
}

/// The control port values lilv asks for, by symbol, while it saves.
struct Saved {
    ports: Vec<(CString, f32)>,
    float: u32,
}

unsafe extern "C" fn saved_port_value(
    symbol: *const c_char,
    user_data: *mut c_void,
    size: *mut u32,
    kind: *mut u32,
) -> *const c_void {
    // SAFETY: lilv calls this during `lilv_state_new_from_instance` with the
    // user data given there (a `Saved`), a port symbol as a C string and two
    // valid out-pointers (lilv.h, LilvGetPortValueFunc).
    unsafe {
        let (saved, symbol) = (&*user_data.cast::<Saved>(), CStr::from_ptr(symbol));
        let port = saved.ports.iter().find(|p| p.0.as_c_str() == symbol);
        (*size, *kind) = if port.is_some() {
            (4, saved.float)
        } else {
            (0, 0)
        };
        port.map_or(ptr::null(), |p| ptr::from_ref(&p.1).cast())
    }
}

impl Lv2Backend {
    fn restore(&self, state: &livi::state::State, text: &str) -> Result<(), String> {
        let live = self
            .live
            .as_ref()
            .expect("state belongs to the live instance");
        // LV2 forbids restoring while `run()` is under way; holding the
        // lock makes the audio thread sit these blocks out.
        let mut audio = lock(&live.shared.audio);
        audio
            .instance
            .restore_state(state)
            .map_err(|e| e.to_string())?;
        audio.settle(&live.shared);
        let mut main = lock(&self.main);
        for port in audio.instance.iter_control_inputs() {
            main.port(port.port_index.0 as u32, port.value, false);
        }
        let held = &mut *main;
        restore_values(&self.params, text, &mut held.values, &mut held.assumed);
        drop((main, audio));
        self.show_ports();
        Ok(())
    }

    /// Make an instance and everything that hangs off it, in place of the
    /// current one.
    fn instantiate(&mut self, rate: f64, max_frames: u32) -> Result<(), String> {
        if !(rate.is_finite() && rate > 0.0) {
            return Err(format!("{rate} is not a sample rate"));
        }
        let builder = FeaturesBuilder {
            min_block_length: 0,
            max_block_length: max_frames as usize,
        };
        let features = self
            .world
            .try_build_features(builder)
            .map_err(|e| e.to_string())?;
        // SAFETY: livi asks that the plugin's binary matches its data and
        // keeps the LV2 contracts for as long as the instance lives.  No
        // host can check that of foreign code; this helper process exists
        // so that a plugin breaking it takes down nothing else.  The rate
        // was checked above.
        let instance = unsafe { self.plugin.instantiate(features.clone(), rate) }
            .map_err(|e| format!("the plugin did not start: {e}"))?;
        let inner = instance.raw().instance();
        let handle = inner.handle();
        let descriptor = inner
            .descriptor()
            .map_or(ptr::null(), |d| ptr::from_ref(d).cast::<c_void>());

        let urid = Urids::new(|uri| features.urid(uri));
        let targets: Vec<Target<u32>> = self
            .params
            .iter()
            .map(|p| match &p.target {
                Target::Port(port) => Target::Port(*port),
                Target::Property(uri, kind) => Target::Property(features.urid(uri), *kind),
            })
            .collect();
        let mut by_urid = Vec::new();
        let mut port_param = vec![None; self.plugin.raw().ports_count()];
        for (id, target) in targets.iter().enumerate() {
            match *target {
                Target::Port(port) => port_param[port] = Some(id as u32),
                Target::Property(property, _) => by_urid.push((property, id as u32)),
            }
        }
        by_urid.sort_unstable();

        let (to_main, from_audio) = RingBuffer::new(TO_MAIN_BYTES);
        let (to_audio, from_ui) = RingBuffer::new(TO_AUDIO_BYTES);
        let p = &self.ports;
        let sequence = |&(_, bytes): &(u32, usize)| LV2AtomSequence::new(&features, bytes);
        let frames = max_frames.max(1) as usize;
        let audio = Audio {
            instance,
            sample_rate: rate,
            seq_in: p.atom_in.iter().map(sequence).collect(),
            seq_out: p.atom_out.iter().map(sequence).collect(),
            outs: vec![0.0; p.audio_out * frames],
            quiet: vec![0.0; frames],
            mono: vec![0.0; if p.main_channels == 1 { frames } else { 0 }],
            mono_key: vec![0.0; if p.key_channels == 1 { frames } else { 0 }],
            max_frames: frames,
            // Not a value any port has, so the first cycle reports them all.
            seen: vec![f32::NAN; p.control_out],
            to_main,
            from_ui,
            scratch: vec![0; TO_AUDIO_BYTES],
        };
        let shared = Arc::new(Shared {
            audio: Mutex::new(audio),
            urid,
            targets,
            by_urid,
            port_param,
            atom_in: p.atom_in.iter().map(|port| port.0).collect(),
            atom_out: p.atom_out.iter().map(|port| port.0).collect(),
            midi: p.midi,
            midi_out: p.midi_out,
            patch: p.patch,
            time: p.time,
            inputs: p.inputs.clone(),
            features: features.clone(),
        });
        lock(&shared.audio).settle(&shared);
        lock(&self.main).link = Some(Link {
            shared: shared.clone(),
            to_audio,
        });
        self.live = Some(Live {
            editor: None,
            shared,
            urid: UridHost::new(features),
            from_audio,
            scratch: vec![0; TO_MAIN_BYTES],
            handle,
            descriptor,
            rate,
            max_frames,
            latency: None,
        });
        Ok(())
    }

    /// The instance, made now if there is none yet.
    fn live(&mut self) -> Result<&mut Live, String> {
        if self.live.is_none() {
            self.instantiate(DEFAULT_RATE, MAX_FRAMES as u32)?;
        }
        Ok(self.live.as_mut().expect("just made"))
    }

    /// Tell the editor the value of every control port that is a
    /// parameter: it knows none when it opens, nor what a restore changed.
    fn show_ports(&self) {
        let Some(editor) = self.live.as_ref().and_then(|live| live.editor.as_ref()) else {
            return;
        };
        let values = lock(&self.main).values.clone();
        for (param, value) in self.params.iter().zip(values) {
            if let Target::Port(port) = param.target {
                editor.port_event(port as u32, 0, &(value as f32).to_ne_bytes());
            }
        }
    }

    /// Take in what the audio thread reported: parameter values, the
    /// latency, and what the editor wants to hear about.
    fn pump(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let s = &live.shared;
        while let Some((port, data)) = audio::recv(&mut live.from_audio, &mut live.scratch) {
            // An atom input's traffic is this host's own `patch:Set`, echoed.
            let (atom_in, atom_out) = (s.atom_in.contains(&port), s.atom_out.contains(&port));
            {
                let mut main = lock(&self.main);
                if atom_in || atom_out {
                    main.atom(data, atom_out);
                } else if let Ok(bytes) = data.try_into() {
                    let value = f32::from_ne_bytes(bytes);
                    main.port(port, value, false);
                    let samples = value.max(0.0) as u32;
                    if self.ports.latency == Some(port as usize)
                        && live
                            .latency
                            .replace(samples)
                            .is_some_and(|old| old != samples)
                    {
                        main.notices.push(Notice::LatencyChanged { samples });
                    }
                }
            }
            if let Some(editor) = live.editor.as_ref().filter(|_| !atom_in) {
                let protocol = if atom_out { s.urid.event_transfer } else { 0 };
                editor.port_event(port, protocol, data);
            }
        }
    }
}

impl Backend for Lv2Backend {
    fn editor_input_pending(&self) -> bool {
        lock(&self.main)
            .link
            .as_ref()
            .is_some_and(|link| link.to_audio.slots() != link.to_audio.buffer().capacity())
    }

    #[cfg(test)]
    fn queue_test_gain(&self, gain: f32) {
        lock(&self.main).ui_wrote(3, 0, &gain.to_ne_bytes());
    }

    fn desc(&self) -> PluginDesc {
        self.desc.clone()
    }

    fn activate(
        &mut self,
        sample_rate: f64,
        max_frames: u32,
    ) -> Result<(Box<dyn Processor>, Activated), String> {
        let fits = |live: &Live| (live.rate, live.max_frames) == (sample_rate, max_frames);
        if !self.live.as_ref().is_some_and(fits) {
            // LV2 fixes the rate and the largest block when the plugin is
            // instantiated, so other settings take another instance.
            let state = match &self.live {
                Some(live) if live.editor.is_some() => {
                    return Err(
                        "close the editor before changing the sample rate or block size".into(),
                    );
                }
                Some(_) => Some(self.state()?),
                None => None,
            };
            self.instantiate(sample_rate, max_frames)?;
            if let Some(state) = state {
                self.set_state(&state)?;
            }
        }
        // The instance has run a block (see `Audio::settle`), which reported
        // its latency.
        self.pump();
        let live = self.live.as_ref().expect("instantiated above");
        let activated = Activated {
            key_channels: self.ports.key_channels as u8,
            latency: live.latency.unwrap_or(0),
            tail: 0,
        };
        Ok((Box::new(Lv2Processor(live.shared.clone())), activated))
    }

    fn deactivate(&mut self, processor: Box<dyn Processor>) {
        // The instance stays, for its state and its editor.
        drop(processor);
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        self.pump();
        let main = lock(&self.main);
        self.params
            .iter()
            .zip(main.values.iter().zip(&main.assumed))
            .map(|(param, (&value, &assumed))| ParamInfo {
                value,
                assumed,
                ..param.info.clone()
            })
            .collect()
    }

    /// Saved through lilv's C interface on the instance's raw handle, not
    /// through livi's `Instance::state`: that takes the instance, which the
    /// audio thread is using, and saving must not make it skip a block.
    /// Hosts save while audio runs as a matter of course.
    fn state(&mut self) -> Result<Vec<u8>, String> {
        self.pump();
        self.live()?;
        let live = self.live.as_ref().expect("made above");
        let (values, assumed) = {
            let main = lock(&self.main);
            (main.values.clone(), main.assumed.clone())
        };
        let value_of = |port: usize, default: f32| {
            let id = live.shared.port_param[port];
            id.map_or(default, |id| values[id as usize] as f32)
        };
        let known = value_lines(&self.params, &values, &assumed);
        let mut saved = Saved {
            ports: self
                .ports
                .control_in
                .iter()
                .map(|(symbol, port, default)| (symbol.clone(), value_of(*port, *default)))
                .collect(),
            float: live.shared.urid.float,
        };
        let (map, unmap) = (
            (&raw const live.urid.map).cast_mut(),
            (&raw const live.urid.unmap).cast_mut(),
        );
        let features = [
            sys::LV2_Feature {
                URI: URID_MAP.as_ptr(),
                data: map.cast(),
            },
            sys::LV2_Feature {
                URI: URID_UNMAP.as_ptr(),
                data: unmap.cast(),
            },
        ];
        let list = [&raw const features[0], &raw const features[1], ptr::null()];
        let (world, uri) = (self.world.raw().as_ptr(), self.plugin.raw().uri());
        let flags = sys::LV2_State_Flags::LV2_STATE_IS_POD.0
            | sys::LV2_State_Flags::LV2_STATE_IS_PORTABLE.0;
        // SAFETY: the world and the plugin in it are alive (`self` owns
        // them) and only this thread uses them.  lilv reads just the two
        // public fields of the instance struct, so one made of the live
        // instance's descriptor and handle stands in for livi's.  `map`,
        // `unmap` and `features` are the C structs their names say (lv2-sys
        // and lilv-sys declare the same layouts) and outlive the calls;
        // `saved` is what `saved_port_value` expects.  The returned state
        // and string are freed here, with lilv's functions.
        unsafe {
            let plugins = lilv::sys::lilv_world_get_all_plugins(world);
            let plugin = lilv::sys::lilv_plugins_get_by_uri(plugins, uri.as_ptr());
            let mut instance = lilv::sys::LilvInstanceImpl {
                lv2_descriptor: live.descriptor.cast(),
                lv2_handle: live.handle,
                pimpl: ptr::null_mut(),
            };
            let none = ptr::null();
            let state = lilv::sys::lilv_state_new_from_instance(
                plugin,
                &mut instance,
                map.cast(),
                none,
                none,
                none,
                none,
                Some(saved_port_value),
                (&raw mut saved).cast(),
                flags,
                list.as_ptr().cast(),
            );
            if state.is_null() {
                return Err("the plugin's state could not be read".into());
            }
            let text = lilv::sys::lilv_state_to_string(
                world,
                map.cast(),
                unmap.cast(),
                state,
                c"urn:kapellmeister:state".as_ptr(),
                none,
            );
            lilv::sys::lilv_state_free(state);
            if text.is_null() {
                return Err("the plugin's state could not be written".into());
            }
            let mut bytes = CStr::from_ptr(text).to_bytes().to_vec();
            lilv::sys::lilv_free(text.cast());
            bytes.extend(known.bytes());
            Ok(bytes)
        }
    }

    fn set_state(&mut self, state: &[u8]) -> Result<Vec<Notice>, String> {
        let text = std::str::from_utf8(state).map_err(|_| "not an LV2 state")?;
        let features = self.live()?.shared.features.clone();
        let state = self
            .world
            .state_from_string(&features, text)
            .map_err(|e| e.to_string())?;
        self.restore(&state, text)?;
        Ok(Vec::new())
    }

    fn presets(&mut self) -> Result<Vec<Preset>, String> {
        Ok(self.list_presets())
    }

    fn load_preset(&mut self, id: &str) -> Result<(), String> {
        self.apply_preset(id)
    }

    fn open_editor(&mut self, parent: u32) -> Result<(u32, u32), String> {
        let source = self.ui.clone()?;
        self.close_editor();
        let plugin = CString::new(self.desc.id.as_str()).map_err(|e| e.to_string())?;
        let controller = &raw const *self.main;
        let live = self.live()?;
        let editor = ui::Editor::open(&source, &plugin, parent, live, controller)?;
        let size = editor.size;
        live.editor = Some(editor);
        self.show_ports();
        self.add_timers.push(TimerRequest {
            id: IDLE_TIMER,
            period: Duration::from_secs_f32(1.0 / ui::UPDATE_RATE),
        });
        Ok(size)
    }

    fn close_editor(&mut self) {
        let editor = self.live.as_mut().and_then(|live| live.editor.take());
        if editor.is_some() {
            self.remove_timers.push(IDLE_TIMER);
        }
    }

    fn editor_resized(&mut self, width: u32, height: u32) {
        if let Some(editor) = self.live.as_ref().and_then(|live| live.editor.as_ref()) {
            editor.resized(width, height);
        }
    }

    fn idle(&mut self, host: &mut Host) {
        self.pump();
        let mut main = lock(&self.main);
        host.notices.append(&mut main.notices);
        host.resize = main.resize.take();
        host.add_timers.append(&mut self.add_timers);
        host.remove_timers.append(&mut self.remove_timers);
        if std::mem::take(&mut self.editor_closed) {
            host.close_editor = true;
            host.notices.push(Notice::EditorClosed);
        }
    }

    fn timer(&mut self, id: u32) {
        let editor = self.live.as_ref().and_then(|live| live.editor.as_ref());
        if id == IDLE_TIMER && editor.is_some_and(|editor| !editor.idle()) {
            // The editor closed itself: stop driving it, and take its
            // window away at the next turn of the main loop.
            self.close_editor();
            self.editor_closed = true;
        }
    }

    fn fd_ready(&mut self, _fd: RawFd) {}
}

/// The values of `patch:writable` parameters that travel with a state, as
/// Turtle comments lilv skips: a restored plugin cannot be asked for them
/// (JUCE's wrapper answers no `patch:Get`), so without them the host would
/// not know after a restore what it knew when it saved. Every property the
/// host knows goes, at its default too; one it only assumed does not.
fn value_lines(params: &[Param], values: &[f64], assumed: &[bool]) -> String {
    let mut lines = String::new();
    for ((param, value), &assumed) in params.iter().zip(values).zip(assumed) {
        if let Target::Property(uri, _) = &param.target
            && !assumed
        {
            lines += &format!("{VALUE_LINE}{} {value}\n", uri.to_string_lossy());
        }
    }
    lines
}

/// The properties after restoring a state whose text is `text`: those its
/// value lines carry are known, the rest back at their declared defaults,
/// assumed.
fn restore_values(params: &[Param], text: &str, values: &mut [f64], assumed: &mut [bool]) {
    let known: HashMap<&str, f64> = text
        .lines()
        .filter_map(|line| line.strip_prefix(VALUE_LINE)?.split_once(' '))
        .filter_map(|(uri, value)| Some((uri, value.parse().ok()?)))
        .collect();
    for ((param, value), assumed) in params.iter().zip(values).zip(assumed) {
        if let Target::Property(uri, _) = &param.target {
            let saved = uri.to_str().ok().and_then(|uri| known.get(uri));
            *value = saved.copied().unwrap_or(param.info.default);
            *assumed = saved.is_none();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_property_is_assumed_until_the_plugin_or_the_host_sets_it() {
        let mut main = Main {
            values: vec![0.5, 0.0],
            assumed: vec![false, true],
            notices: Vec::new(),
            resize: None,
            link: None,
        };
        main.set(1, 0.87, true);
        assert_eq!(main.assumed, [false, false]);
        assert_eq!(main.values, [0.5, 0.87]);
        assert!(matches!(
            main.notices.as_slice(),
            [Notice::ParamEdit {
                id: 1,
                edit: Edit::Value(0.87),
                at_ns: Some(_)
            }]
        ));
    }

    #[test]
    fn a_saved_state_carries_every_known_property_and_no_guess() {
        let property = |uri: &str| Param {
            info: ParamInfo::default(),
            target: Target::Property(CString::new(uri).unwrap(), Kind::Float),
        };
        let port = Param {
            info: ParamInfo::default(),
            target: Target::Port(3),
        };
        let params = [property("urn:volume"), property("urn:cutoff"), port];
        // The volume reported exactly its default, 0; the cutoff never
        // reported anything.
        let text = value_lines(&params, &[0.0, 0.0, 0.5], &[false, true, false]);
        assert_eq!(text, format!("{VALUE_LINE}urn:volume 0\n"));
        let (mut values, mut assumed) = (vec![0.7, 0.7, 0.5], vec![true, false, false]);
        restore_values(&params, &text, &mut values, &mut assumed);
        assert_eq!(values, [0.0, 0.0, 0.5]);
        assert_eq!(assumed, [false, true, false]);
    }
}
