//! A `.vst3` bundle's library: entry and exit calls, factory, classes.
//!
//! The load sequence (the `dlopen` handle for `ModuleEntry`, the factory
//! only after it, `ModuleExit` before unloading) follows the Linux module
//! loader of the `vst3-host` crate (MIT, see NOTICE).

use std::ffi::c_void;
use std::path::Path;

use libloading::os::unix::Library;
use vst3::Steinberg::{
    FIDString, FUnknown, IPluginFactory, IPluginFactory2, IPluginFactory2Trait, IPluginFactory3,
    IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, PClassInfoW, PFactoryInfo,
    TUID, kResultOk,
};
use vst3::{ComPtr, Interface};

use super::{chars, check, wide};

type EntryFn = unsafe extern "C" fn(*mut c_void) -> bool;
type ExitFn = unsafe extern "C" fn() -> bool;
type FactoryFn = unsafe extern "C" fn() -> *mut IPluginFactory;

/// The category of the classes a host can load as plugins
/// (`kVstAudioEffectClass`).
const AUDIO_CLASS: &str = "Audio Module Class";

/// One audio-effect class of a module.
pub struct ClassInfo {
    pub cid: TUID,
    /// `cid` as 32 hex digits.
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// E.g. "Instrument|Synth".
    pub sub_categories: String,
}

/// A loaded module, between its `ModuleEntry` and its `ModuleExit`.
pub struct Module {
    factory: Option<ComPtr<IPluginFactory>>,
    exit: ExitFn,
    /// Unloaded after `drop` has run.
    _library: Library,
}

impl Module {
    /// Load the library of the bundle directory `bundle`:
    /// `Contents/<arch>-linux/<bundle name>.so`.
    pub fn load(bundle: &Path) -> Result<Module, String> {
        let mut file = bundle
            .file_stem()
            .ok_or_else(|| format!("{}: not a .vst3 bundle", bundle.display()))?
            .to_os_string();
        file.push(".so");
        let library = bundle
            .join("Contents")
            .join(format!("{}-linux", std::env::consts::ARCH))
            .join(file);
        let symbol = |e| format!("{}: {e}", library.display());
        // SAFETY: loading a plugin runs its initialisers, which is what this
        // process exists for; the three symbols are the VST3 module API
        // with the signatures of the SDK, and the copied function pointers
        // are only called while `_library` keeps the code mapped.
        let (lib, handle, entry, exit, factory) = unsafe {
            let lib = Library::new(&library).map_err(symbol)?;
            // `ModuleEntry` wants the `dlopen` handle, which libloading
            // only gives away whole.
            let handle = lib.into_raw();
            let lib = Library::from_raw(handle);
            let entry = *lib.get::<EntryFn>(b"ModuleEntry\0").map_err(symbol)?;
            let exit = *lib.get::<ExitFn>(b"ModuleExit\0").map_err(symbol)?;
            let factory = *lib
                .get::<FactoryFn>(b"GetPluginFactory\0")
                .map_err(symbol)?;
            (lib, handle, entry, exit, factory)
        };
        // SAFETY: the module's first call, with its own handle.
        if !unsafe { entry(handle) } {
            return Err(format!("{}: ModuleEntry failed", library.display()));
        }
        // From here on the module is owed its `ModuleExit`: `Drop` pays.
        let mut module = Module {
            factory: None,
            exit,
            _library: lib,
        };
        // SAFETY: after `ModuleEntry`; the call returns null or one
        // reference to the factory, which the `ComPtr` takes over.
        module.factory = unsafe { ComPtr::from_raw(factory()) };
        if module.factory.is_none() {
            return Err(format!("{}: no plugin factory", library.display()));
        }
        Ok(module)
    }

    fn factory(&self) -> &ComPtr<IPluginFactory> {
        self.factory
            .as_ref()
            .expect("the factory lives until the module is dropped")
    }

    /// Newer factories want the host context before they create anything.
    pub fn set_host_context(&self, context: *mut FUnknown) {
        if let Some(factory) = self.factory().cast::<IPluginFactory3>() {
            // SAFETY: the factory is live; `context` is a live host object
            // that the caller keeps until after this module is dropped.
            unsafe { factory.setHostContext(context) };
        }
    }

    /// The ids (32 hex digits) of every audio-effect class in the module.
    pub fn class_ids(&self) -> Vec<String> {
        let factory = self.factory();
        let mut ids = Vec::new();
        // SAFETY: as in `class`.
        unsafe {
            for index in 0..factory.countClasses() {
                let mut info: PClassInfo = std::mem::zeroed();
                if factory.getClassInfo(index, &mut info) == kResultOk
                    && chars(&info.category) == AUDIO_CLASS
                {
                    ids.push(
                        info.cid
                            .iter()
                            .map(|&b| format!("{:02X}", b as u8))
                            .collect(),
                    );
                }
            }
        }
        ids
    }

    /// The audio-effect class whose id is `plugin_id` (32 hex digits), or
    /// the first one if `plugin_id` is empty.
    pub fn class(&self, plugin_id: &str) -> Result<ClassInfo, String> {
        let factory = self.factory();
        let factory2 = factory.cast::<IPluginFactory2>();
        let factory3 = factory.cast::<IPluginFactory3>();
        // SAFETY: the factories are live and used on this thread; every
        // info struct is plain data (all-zero is valid) and a valid
        // out-pointer for the call that fills it.
        unsafe {
            let mut module_info: PFactoryInfo = std::mem::zeroed();
            factory.getFactoryInfo(&mut module_info);
            for index in 0..factory.countClasses() {
                let mut info: PClassInfo = std::mem::zeroed();
                if factory.getClassInfo(index, &mut info) != kResultOk
                    || chars(&info.category) != AUDIO_CLASS
                {
                    continue;
                }
                let id: String = info
                    .cid
                    .iter()
                    .map(|&b| format!("{:02X}", b as u8))
                    .collect();
                if !plugin_id.is_empty() && !id.eq_ignore_ascii_case(plugin_id) {
                    continue;
                }
                let mut class = ClassInfo {
                    cid: info.cid,
                    id,
                    name: chars(&info.name),
                    vendor: String::new(),
                    version: String::new(),
                    sub_categories: String::new(),
                };
                let mut unicode: PClassInfoW = std::mem::zeroed();
                let mut ascii: PClassInfo2 = std::mem::zeroed();
                if let Some(f) = &factory3
                    && f.getClassInfoUnicode(index, &mut unicode) == kResultOk
                {
                    class.name = wide(&unicode.name);
                    class.vendor = wide(&unicode.vendor);
                    class.version = wide(&unicode.version);
                    class.sub_categories = chars(&unicode.subCategories);
                } else if let Some(f) = &factory2
                    && f.getClassInfo2(index, &mut ascii) == kResultOk
                {
                    class.vendor = chars(&ascii.vendor);
                    class.version = chars(&ascii.version);
                    class.sub_categories = chars(&ascii.subCategories);
                }
                if class.vendor.is_empty() {
                    class.vendor = chars(&module_info.vendor);
                }
                return Ok(class);
            }
        }
        Err(if plugin_id.is_empty() {
            "the module has no audio plugin class".to_string()
        } else {
            format!("the module has no audio plugin class {plugin_id}")
        })
    }

    /// A new object of class `cid`, as its interface `I`.
    pub fn create<I: Interface>(&self, cid: &TUID) -> Result<ComPtr<I>, String> {
        let mut object: *mut c_void = std::ptr::null_mut();
        // SAFETY: both ids are 16 bytes as `createInstance` reads them; on
        // success `object` is one reference to an `I`, which the `ComPtr`
        // takes over.
        unsafe {
            check(
                self.factory().createInstance(
                    cid.as_ptr(),
                    I::IID.as_ptr() as FIDString,
                    &mut object,
                ),
                "IPluginFactory::createInstance",
            )?;
            ComPtr::from_raw(object.cast::<I>())
                .ok_or_else(|| "IPluginFactory::createInstance returned nothing".to_string())
        }
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // The factory is the module's last object.
        self.factory = None;
        // SAFETY: `ModuleEntry` succeeded (no `Module` exists otherwise) and
        // nothing of the module is in use: its owner releases every object
        // before it drops the module.  The library unloads after this.
        unsafe { (self.exit)() };
    }
}
