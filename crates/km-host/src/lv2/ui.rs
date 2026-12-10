//! An LV2 plugin's own editor, embedded in the helper's X11 window.
//!
//! Only `ui:X11UI` is hosted, and without suil: the UI's shared object is
//! loaded and driven directly through `lv2ui_descriptor`.

use std::ffi::{CStr, CString, c_int, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, PoisonError};

use livi::lilv;
use lv2_sys as sys;
use x11rb::protocol::xproto::ConnectionExt as _;

use super::{Live, Main, UridHost};

const PARENT: &CStr = c"http://lv2plug.in/ns/extensions/ui#parent";
const RESIZE: &CStr = c"http://lv2plug.in/ns/extensions/ui#resize";
const TOUCH: &CStr = c"http://lv2plug.in/ns/extensions/ui#touch";
const IDLE_INTERFACE: &CStr = c"http://lv2plug.in/ns/extensions/ui#idleInterface";
const INSTANCE_ACCESS: &CStr = c"http://lv2plug.in/ns/ext/instance-access";
const DATA_ACCESS: &CStr = c"http://lv2plug.in/ns/ext/data-access";
const OPTIONS: &CStr = c"http://lv2plug.in/ns/ext/options#options";

/// The features an editor is given, hence the ones it may require.
const PROVIDED: [&CStr; 9] = [
    PARENT,
    RESIZE,
    TOUCH,
    IDLE_INTERFACE,
    INSTANCE_ACCESS,
    DATA_ACCESS,
    OPTIONS,
    super::URID_MAP,
    super::URID_UNMAP,
];

/// The all-zero option that ends an options list.
const END: sys::LV2_Options_Option = sys::LV2_Options_Option {
    context: 0,
    subject: 0,
    key: 0,
    size: 0,
    type_: 0,
    value: ptr::null(),
};

/// Editor updates per second: the rate of the timer behind `Editor::idle`.
pub const UPDATE_RATE: f32 = 30.0;

/// Where a plugin's X11 editor lives.
#[derive(Clone)]
pub struct Source {
    uri: CString,
    binary: PathBuf,
    /// With the trailing slash LV2 asks for.
    bundle: CString,
    /// Whether the user may resize it (it does not say `ui:noUserResize`
    /// or `ui:fixedSize`).
    resizable: bool,
}

/// The plugin's X11 editor, or why it has none this host can show.
pub fn find(world: &lilv::World, plugin: &lilv::plugin::Plugin) -> Result<Source, String> {
    let uis = plugin.uis().ok_or("the plugin has no interface")?;
    let x11 = world.new_uri("http://lv2plug.in/ns/extensions/ui#X11UI");
    let required = world.new_uri("http://lv2plug.in/ns/lv2core#requiredFeature");
    let mut why = "only X11 interfaces are supported".to_string();
    for ui in uis.iter().filter(|ui| ui.is_a(&x11)) {
        let uri = ui.uri();
        // The manifest only names the UI; what it requires is in its own file.
        let _ = world.load_resource(&uri);
        let missing = world
            .find_nodes(Some(&uri), &required, None)
            .iter()
            .find(|f| !PROVIDED.iter().any(|p| p.to_str().ok() == f.as_uri()));
        if let Some(feature) = missing {
            why = format!(
                "the plugin's interface requires {}, which this host lacks",
                feature.as_uri().unwrap_or("an unnamed feature")
            );
            continue;
        }
        let path = |node: Option<lilv::node::Node>| node.and_then(|n| n.path()).map(|p| p.1);
        let (Some(binary), Some(bundle)) = (path(ui.binary_uri()), path(ui.bundle_uri())) else {
            why = "the plugin's interface is not a local file".to_string();
            continue;
        };
        // JUCE lists `noUserResize` as extension data, others as a feature:
        // any mention counts.
        let says = |name: &str| {
            let feature = world.new_uri(&format!("http://lv2plug.in/ns/extensions/ui#{name}"));
            world.ask(Some(&uri), None, Some(&feature))
        };
        if let (Some(id), Ok(bundle)) = (uri.as_uri(), CString::new(bundle)) {
            return Ok(Source {
                uri: CString::new(id).unwrap_or_default(),
                binary: binary.into(),
                bundle,
                resizable: !says("noUserResize") && !says("fixedSize"),
            });
        }
    }
    Err(why)
}

/// What the features point to; the UI may keep the pointers while it lives.
struct Data {
    resize: sys::LV2UI_Resize,
    touch: sys::LV2UI_Touch,
    access: sys::LV2_Extension_Data_Feature,
    options: [sys::LV2_Options_Option; 3],
    sample_rate: f32,
    update_rate: f32,
}

pub struct Editor {
    handle: sys::LV2UI_Handle,
    descriptor: *const sys::LV2UI_Descriptor,
    idle: Option<unsafe extern "C" fn(sys::LV2UI_Handle) -> c_int>,
    /// The UI's own resize interface, if the user may resize it.
    resize: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int>,
    /// The size the editor asked for.
    pub size: (u32, u32),
    _data: Box<Data>,
    /// The UI's code: dropped, and so unloaded, last.
    _lib: libloading::Library,
}

/// The `Main` behind the pointer a UI callback is handed.
///
/// # Safety
/// `main` must be the controller pointer `Editor::open` was given.
unsafe fn main_of<'a>(main: *mut c_void) -> std::sync::MutexGuard<'a, Main> {
    // SAFETY: the pointer is the backend's boxed `Mutex<Main>`, which
    // outlives every editor (the backend drops its editor first).
    let main = unsafe { &*main.cast::<Mutex<Main>>() };
    main.lock().unwrap_or_else(PoisonError::into_inner)
}

unsafe extern "C" fn write(
    controller: *mut c_void,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    if buffer.is_null() {
        return;
    }
    // SAFETY: `controller` is what `open` passed to the UI, and the UI
    // promises `size` readable bytes at `buffer` for this call (ui.h).
    unsafe {
        let data = std::slice::from_raw_parts(buffer.cast::<u8>(), size as usize);
        main_of(controller).ui_wrote(port, protocol, data);
    }
}

unsafe extern "C" fn touch(handle: *mut c_void, port: u32, grabbed: bool) {
    // SAFETY: `handle` is the controller pointer `open` put in the feature.
    unsafe { main_of(handle) }.touch(port, grabbed);
}

unsafe extern "C" fn resize(handle: *mut c_void, width: c_int, height: c_int) -> c_int {
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        return 1;
    };
    // SAFETY: `handle` is the controller pointer `open` put in the feature.
    unsafe { main_of(handle) }.resize = Some((width, height));
    0
}

/// What X says the size of `window` is.
fn geometry(window: u32) -> Option<(u32, u32)> {
    let (conn, _) = x11rb::connect(None).ok()?;
    let geometry = conn.get_geometry(window).ok()?.reply().ok()?;
    Some((u32::from(geometry.width), u32::from(geometry.height)))
}

impl Editor {
    /// Create the editor of the plugin `plugin` (its URI), for the
    /// instance `live`, as a child of the X11 window `parent`.
    ///
    /// `controller` is the backend's `Mutex<Main>`, which the caller must
    /// not hold locked across any call into the editor.
    pub fn open(
        source: &Source,
        plugin: &CStr,
        parent: u32,
        live: &Live,
        controller: *const Mutex<Main>,
    ) -> Result<Editor, String> {
        let failed = |what: &str| format!("{}: {what}", source.binary.display());
        let urid: &UridHost = &live.urid;
        let controller = controller.cast_mut().cast::<c_void>();
        // SAFETY: loading a shared object runs its initialisers.  It is the
        // plugin's own code, which this helper process exists to contain.
        let lib = unsafe { libloading::Library::new(&source.binary) }
            .map_err(|e| failed(&e.to_string()))?;
        // SAFETY: `lv2ui_descriptor` has this signature in every LV2 UI
        // binary (ui.h); it returns descriptors with a C string URI until a
        // null one ends the list.
        let ui = unsafe {
            type Entry = unsafe extern "C" fn(u32) -> *const sys::LV2UI_Descriptor;
            let entry = lib
                .get::<Entry>(b"lv2ui_descriptor\0")
                .map_err(|e| failed(&e.to_string()))?;
            (0..)
                .map(|i| entry(i))
                .take_while(|d| !d.is_null())
                .find(|&d| CStr::from_ptr((*d).URI) == source.uri.as_c_str())
                .ok_or_else(|| failed("the interface is not in this file"))?
        };

        let float = urid.map_uri(c"http://lv2plug.in/ns/ext/atom#Float");
        let option = |key: &CStr, value: *const f32| sys::LV2_Options_Option {
            context: 0, // LV2_OPTIONS_INSTANCE
            subject: 0,
            key: urid.map_uri(key),
            size: 4,
            type_: float,
            value: value.cast(),
        };
        let mut data = Box::new(Data {
            resize: sys::LV2UI_Resize {
                handle: controller,
                ui_resize: Some(resize),
            },
            touch: sys::LV2UI_Touch {
                handle: controller,
                touch: Some(touch),
            },
            // SAFETY: `live.descriptor` is the live instance's
            // `LV2_Descriptor`, which lv2-sys and lilv declare alike.
            access: sys::LV2_Extension_Data_Feature {
                data_access: unsafe {
                    (*live.descriptor.cast::<sys::LV2_Descriptor>()).extension_data
                },
            },
            options: [END; 3],
            sample_rate: live.rate as f32,
            update_rate: UPDATE_RATE,
        });
        data.options = [
            option(
                c"http://lv2plug.in/ns/ext/parameters#sampleRate",
                &raw const data.sample_rate,
            ),
            option(
                c"http://lv2plug.in/ns/extensions/ui#updateRate",
                &raw const data.update_rate,
            ),
            END,
        ];
        let feature = |uri: &CStr, data: *mut c_void| sys::LV2_Feature {
            URI: uri.as_ptr(),
            data,
        };
        // In the order of `PROVIDED`.
        let features = [
            feature(PARENT, parent as usize as *mut c_void),
            feature(RESIZE, (&raw mut data.resize).cast()),
            feature(TOUCH, (&raw mut data.touch).cast()),
            feature(IDLE_INTERFACE, ptr::null_mut()),
            feature(INSTANCE_ACCESS, live.handle),
            feature(DATA_ACCESS, (&raw mut data.access).cast()),
            feature(OPTIONS, data.options.as_mut_ptr().cast()),
            feature(super::URID_MAP, (&raw const urid.map).cast_mut().cast()),
            feature(super::URID_UNMAP, (&raw const urid.unmap).cast_mut().cast()),
        ];
        let list: Vec<*const sys::LV2_Feature> = features
            .iter()
            .map(ptr::from_ref)
            .chain([ptr::null()])
            .collect();

        let mut widget = ptr::null_mut();
        // SAFETY: `ui` is a descriptor of the loaded library; the strings are
        // C strings and the feature list is null-terminated, as
        // `LV2UI_Descriptor::instantiate` wants.  What the features point to
        // lives in `data`, `urid` and the plugin instance, all of which
        // outlive the editor; the callbacks take the controller.  The caller
        // is on the plugin's main thread.
        let handle = unsafe {
            let instantiate = (*ui).instantiate.ok_or_else(|| failed("no instantiate"))?;
            instantiate(
                ui,
                plugin.as_ptr(),
                source.bundle.as_ptr(),
                Some(write),
                controller,
                &mut widget,
                list.as_ptr(),
            )
        };
        if handle.is_null() {
            return Err("the plugin's interface did not open".into());
        }
        // SAFETY: `extension_data` takes a C string and returns null or the
        // named interface struct (ui.h), valid while the library is loaded.
        let interface = |uri: &CStr| unsafe {
            (*ui)
                .extension_data
                .map_or(ptr::null(), |get| get(uri.as_ptr()))
        };
        // SAFETY: non-null results are the structs the two URIs stand for.
        let (idle, resize) = unsafe {
            (
                interface(IDLE_INTERFACE)
                    .cast::<sys::LV2UI_Idle_Interface>()
                    .as_ref()
                    .and_then(|i| i.idle),
                interface(RESIZE)
                    .cast::<sys::LV2UI_Resize>()
                    .as_ref()
                    .and_then(|r| r.ui_resize)
                    .filter(|_| source.resizable),
            )
        };
        let mut editor = Editor {
            handle,
            descriptor: ui,
            idle,
            resize,
            size: (0, 0),
            _data: data,
            _lib: lib,
        };
        // The size: what the UI asked for while it was created, else the
        // size of the window it made (the widget of an X11 UI is its id).
        // SAFETY: `controller` is the caller's `Mutex<Main>`.
        let asked = unsafe { main_of(controller) }.resize.take();
        editor.size = asked
            .or_else(|| geometry(widget as usize as u32))
            .ok_or("the plugin's interface did not say how large it is")?;
        Ok(editor)
    }

    /// Let the UI handle its events and repaint.  `false` once it has
    /// closed itself.
    pub fn idle(&self) -> bool {
        // SAFETY: the idle interface of a live UI, on the main thread.
        self.idle
            .is_none_or(|idle| unsafe { idle(self.handle) } == 0)
    }

    /// Tell the UI what happened at a port: a float for a control port
    /// (`protocol` 0), an atom for `atom:eventTransfer`.
    pub fn port_event(&self, port: u32, protocol: u32, data: &[u8]) {
        // SAFETY: reading a field of the live library's descriptor.
        let Some(port_event) = (unsafe { (*self.descriptor).port_event }) else {
            return;
        };
        // Atoms are read as 64-bit aligned; a byte buffer need not be.
        let aligned: Vec<u64> = data
            .chunks(8)
            .map(|chunk| {
                let mut word = [0; 8];
                word[..chunk.len()].copy_from_slice(chunk);
                u64::from_ne_bytes(word)
            })
            .collect();
        // SAFETY: a live UI on the main thread; `aligned` holds `data.len()`
        // bytes and the UI does not keep the pointer (ui.h).
        unsafe {
            port_event(
                self.handle,
                port,
                data.len() as u32,
                protocol,
                aligned.as_ptr().cast(),
            );
        }
    }

    /// The user gave the window this size.
    pub fn resized(&self, width: u32, height: u32) {
        if let Some(resize) = self.resize {
            // SAFETY: the UI's own resize interface takes its handle (ui.h).
            unsafe { resize(self.handle, width as c_int, height as c_int) };
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // SAFETY: `handle` came from this descriptor's `instantiate` and is
        // not used again; the library is still loaded (fields drop after).
        unsafe {
            if let Some(cleanup) = (*self.descriptor).cleanup {
                cleanup(self.handle);
            }
        }
    }
}
