//! The host objects a plugin calls on the main thread: the host context,
//! the component handler and the stream states travel in.
//!
//! All three lock internally and never call back into the plugin, so a call
//! from a plugin's own thread is safe.  What they implement follows the
//! host objects of the `vst3-host` crate (MIT, see NOTICE), rewritten for a
//! helper whose audio thread is separate.

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rtrb::Producer;
use vst3::Steinberg::IBStream_::IStreamSeekMode_::{kIBSeekCur, kIBSeekEnd, kIBSeekSet};
use vst3::Steinberg::Vst::RestartFlags_::{kIoChanged, kReloadComponent};
use vst3::Steinberg::Vst::{
    IComponentHandler, IComponentHandlerTrait, IHostApplication, IHostApplicationTrait, String128,
};
use vst3::Steinberg::{
    IBStream, IBStreamTrait, TUID, kInvalidArgument, kNotImplemented, kResultOk, tresult,
};
use vst3::{Class, ComWrapper};

const SEEK_SET: i32 = kIBSeekSet as i32;
const SEEK_CUR: i32 = kIBSeekCur as i32;
const SEEK_END: i32 = kIBSeekEnd as i32;

/// A panic while a lock was held must not take the helper down with it.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The host context handed to `initialize`.
pub struct HostApp;

impl Class for HostApp {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for HostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        // SAFETY: the plugin passes a `String128` to fill, or null.
        let Some(name) = (unsafe { name.as_mut() }) else {
            return kInvalidArgument;
        };
        *name = [0; 128];
        for (dst, unit) in name.iter_mut().zip("Kapellmeister".encode_utf16()) {
            *dst = unit;
        }
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        _cid: *mut TUID,
        _iid: *mut TUID,
        obj: *mut *mut c_void,
    ) -> tresult {
        // shortcut: the host makes no IMessage/IAttributeList, so a plugin
        // whose halves talk through host-made messages loses that channel;
        // add both objects when such a plugin needs hosting.
        // SAFETY: `obj` is the plugin's out-pointer, or null.
        if let Some(obj) = unsafe { obj.as_mut() } {
            *obj = std::ptr::null_mut();
        }
        kNotImplemented
    }
}

/// A parameter value on its way between the threads: id and normalized
/// value.
pub type Change = (u32, f64);

/// One step of the user moving a control in the plugin's window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    Begin,
    /// Normalized; the main loop converts it to the plain value.
    Value(f64),
    End,
}

#[derive(Default)]
struct Pending {
    edits: Vec<(u32, Gesture, u64)>,
    /// To the audio thread while the plugin is active.
    to_audio: Option<Producer<Change>>,
}

impl Pending {
    fn audio_pending(&self) -> bool {
        self.to_audio
            .as_ref()
            .is_some_and(|ring| ring.slots() != ring.buffer().capacity())
    }
}

/// `IComponentHandler`: what the controller tells its host.  Requests are
/// only recorded here; `Backend::idle` acts on them.
#[derive(Default)]
pub struct Handler {
    pending: Mutex<Pending>,
    restart: AtomicI32,
}

impl Handler {
    fn edit(&self, id: u32, gesture: Gesture) -> tresult {
        let at_ns = km_ipc::handover::now_ns();
        let mut pending = lock(&self.pending);
        // The plugin does not apply its controller's edits to its processor
        // itself: the host passes them on with the next block.  A full ring
        // drops the value; the next movement of the control follows.
        if let (Gesture::Value(value), Some(to_audio)) = (gesture, pending.to_audio.as_mut()) {
            let _ = to_audio.push((id, value));
        }
        pending.edits.push((id, gesture, at_ns));
        kResultOk
    }

    /// Pass a value the host set on the controller to the processor with
    /// the next block, as an edit of the plugin's would go; whether it went
    /// (a full ring, or no processor, takes nothing).
    pub fn to_audio(&self, id: u32, value: f64) -> bool {
        let mut pending = lock(&self.pending);
        let ring = pending.to_audio.as_mut();
        ring.is_some_and(|ring| ring.push((id, value)).is_ok())
    }

    pub fn editor_input_pending(&self) -> bool {
        let pending = lock(&self.pending);
        // The processor can already have taken this turn's edit but still be
        // applying it. Wait for a block boundary in that case too.
        pending.audio_pending()
            || pending
                .edits
                .iter()
                .any(|(_, edit, _)| matches!(edit, Gesture::Value(_)))
    }

    /// Wait until the audio thread has taken every value passed to it, at
    /// most `timeout`; whether it did.
    pub fn wait_taken(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        loop {
            if !lock(&self.pending).audio_pending() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn take_edits(&self) -> Vec<(u32, Gesture, u64)> {
        std::mem::take(&mut lock(&self.pending).edits)
    }

    pub fn set_audio(&self, to_audio: Option<Producer<Change>>) {
        lock(&self.pending).to_audio = to_audio;
    }

    /// The restart flags raised since the last call.
    pub fn take_restart(&self) -> i32 {
        self.restart.swap(0, Ordering::Relaxed)
    }

    pub fn forget_restart(&self, flags: i32) {
        self.restart.fetch_and(!flags, Ordering::Relaxed);
    }
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, id: u32) -> tresult {
        self.edit(id, Gesture::Begin)
    }

    unsafe fn performEdit(&self, id: u32, value_normalized: f64) -> tresult {
        self.edit(id, Gesture::Value(value_normalized))
    }

    unsafe fn endEdit(&self, id: u32) -> tresult {
        self.edit(id, Gesture::End)
    }

    unsafe fn restartComponent(&self, flags: i32) -> tresult {
        self.restart.fetch_or(flags, Ordering::Relaxed);
        // Only the app can take the plugin out of processing and back.
        if flags & (kReloadComponent | kIoChanged) != 0 {
            kNotImplemented
        } else {
            kResultOk
        }
    }
}

/// `IBStream` over memory: the bytes and the cursor, which never passes the
/// end.
#[derive(Default)]
pub struct Stream {
    inner: Mutex<(Vec<u8>, usize)>,
}

impl Stream {
    pub fn new(data: Vec<u8>) -> ComWrapper<Stream> {
        ComWrapper::new(Stream {
            inner: Mutex::new((data, 0)),
        })
    }

    pub fn take(&self) -> Vec<u8> {
        let mut inner = lock(&self.inner);
        inner.1 = 0;
        std::mem::take(&mut inner.0)
    }

    pub fn rewind(&self) {
        lock(&self.inner).1 = 0;
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, num_bytes: i32, num_read: *mut i32) -> tresult {
        if buffer.is_null() || num_bytes < 0 {
            return kInvalidArgument;
        }
        let mut inner = lock(&self.inner);
        let (data, pos) = &mut *inner;
        let n = (num_bytes as usize).min(data.len() - *pos);
        // SAFETY: the plugin's buffer holds `num_bytes` >= `n` bytes, and
        // `pos + n` is within `data`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(*pos), buffer.cast(), n) };
        *pos += n;
        // SAFETY: an optional out-pointer of the plugin.
        if let Some(num_read) = unsafe { num_read.as_mut() } {
            *num_read = n as i32;
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, num_bytes: i32, num_written: *mut i32) -> tresult {
        if buffer.is_null() || num_bytes < 0 {
            return kInvalidArgument;
        }
        // SAFETY: the plugin's buffer holds `num_bytes` initialised bytes.
        let source = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), num_bytes as usize) };
        let mut inner = lock(&self.inner);
        let (data, pos) = &mut *inner;
        let end = *pos + source.len();
        if end > data.len() {
            data.resize(end, 0);
        }
        data[*pos..end].copy_from_slice(source);
        *pos = end;
        // SAFETY: an optional out-pointer of the plugin.
        if let Some(num_written) = unsafe { num_written.as_mut() } {
            *num_written = num_bytes;
        }
        kResultOk
    }

    unsafe fn seek(&self, offset: i64, mode: i32, result: *mut i64) -> tresult {
        let mut inner = lock(&self.inner);
        let (data, pos) = &mut *inner;
        let base = match mode {
            SEEK_SET => 0,
            SEEK_CUR => *pos as i64,
            SEEK_END => data.len() as i64,
            _ => return kInvalidArgument,
        };
        let Some(target) = base
            .checked_add(offset)
            .filter(|target| (0..=data.len() as i64).contains(target))
        else {
            return kInvalidArgument;
        };
        *pos = target as usize;
        // SAFETY: an optional out-pointer of the plugin.
        if let Some(result) = unsafe { result.as_mut() } {
            *result = target;
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut i64) -> tresult {
        // SAFETY: the plugin's out-pointer, or null.
        let Some(out) = (unsafe { pos.as_mut() }) else {
            return kInvalidArgument;
        };
        *out = lock(&self.inner).1 as i64;
        kResultOk
    }
}

#[cfg(test)]
mod tests {
    use vst3::ComPtr;

    use super::*;

    #[test]
    fn stream_reads_back_what_was_written_and_refuses_bad_seeks() {
        let stream = Stream::new(Vec::new());
        let s: ComPtr<IBStream> = stream.to_com_ptr().unwrap();
        let mut bytes = *b"state";
        let (mut n, mut at) = (0i32, 0i64);
        // SAFETY: every pointer is to a live local of the stated size.
        unsafe {
            assert_eq!(s.write(bytes.as_mut_ptr().cast(), 5, &mut n), kResultOk);
            assert_eq!(n, 5);
            assert_eq!(s.seek(-4, SEEK_END, &mut at), kResultOk);
            assert_eq!(at, 1);
            assert_eq!(s.seek(6, SEEK_SET, &mut at), kInvalidArgument);
            let mut back = [0u8; 8];
            // A read past the end is short, not an error.
            assert_eq!(s.read(back.as_mut_ptr().cast(), 8, &mut n), kResultOk);
            assert_eq!((n, &back[..4]), (4, &b"tate"[..]));
            assert_eq!(s.tell(&mut at), kResultOk);
            assert_eq!(at, 5);
        }
        assert_eq!(stream.take(), b"state");
    }

    #[test]
    fn edits_reach_the_main_loop_in_order_and_values_reach_the_audio_ring() {
        let handler = ComWrapper::new(Handler::default());
        let h: ComPtr<IComponentHandler> = handler.to_com_ptr().unwrap();
        let (tx, mut rx) = rtrb::RingBuffer::new(4);
        handler.set_audio(Some(tx));
        // SAFETY: the handler is live; its methods take plain values.
        unsafe {
            h.beginEdit(7);
            h.performEdit(7, 0.25);
            h.endEdit(7);
            assert_eq!(h.restartComponent(8), kResultOk);
            assert_eq!(h.restartComponent(1), kNotImplemented);
        }
        assert!(handler.editor_input_pending());
        assert_eq!(rx.pop(), Ok((7, 0.25)));
        assert!(handler.editor_input_pending());
        assert!(matches!(handler.take_edits().as_slice(),
            [(7, Gesture::Begin, first), (7, Gesture::Value(0.25), value), (7, Gesture::End, last)]
                if *first > 0 && first <= value && value <= last));
        assert!(!handler.editor_input_pending());
        assert!(rx.pop().is_err());
        assert!(handler.wait_taken(Duration::ZERO));
        assert!(handler.to_audio(9, 1.0));
        assert!(handler.editor_input_pending());
        assert!(!handler.wait_taken(Duration::from_millis(5)));
        let taker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            rx.pop()
        });
        assert!(handler.wait_taken(Duration::from_secs(5)));
        assert_eq!(taker.join().unwrap(), Ok((9, 1.0)));
        // A full ring takes nothing more, and says so; so does no ring.
        let full = ComWrapper::new(Handler::default());
        let (tx, _rx) = rtrb::RingBuffer::new(2);
        full.set_audio(Some(tx));
        assert!(full.to_audio(1, 0.0) && full.to_audio(1, 0.5));
        assert!(!full.to_audio(1, 1.0));
        assert!(!ComWrapper::new(Handler::default()).to_audio(1, 1.0));
        handler.forget_restart(1);
        assert_eq!(handler.take_restart(), 8);
        assert_eq!(handler.take_restart(), 0);
    }
}
