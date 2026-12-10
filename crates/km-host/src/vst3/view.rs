//! The editor: a plugin view embedded in the helper's X11 window, and the
//! run loop the view's toolkit lives on.
//!
//! The frame object and the snapshot-then-call rule of its run loop follow
//! `HostPlugFrame` of the `vst3-host` crate (MIT, see NOTICE); here the
//! registrations are handed to the helper's main loop instead of polled.

use std::ffi::c_void;
use std::os::fd::RawFd;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use vst3::Steinberg::Linux::{
    FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler,
    ITimerHandlerTrait, TimerInterval,
};
use vst3::Steinberg::Vst::ViewType::kEditor;
use vst3::Steinberg::Vst::{IEditController, IEditControllerTrait};
use vst3::Steinberg::{
    IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, ViewRect, kInvalidArgument,
    kPlatformTypeX11EmbedWindowID, kResultFalse, kResultOk, kResultTrue, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use super::host::lock;
use super::raw;
use crate::backend::{Host, TimerRequest};

#[derive(Default)]
struct Loop {
    fds: Vec<(ComPtr<IEventHandler>, RawFd)>,
    timers: Vec<(u32, ComPtr<ITimerHandler>, Duration)>,
    last_timer: u32,
    /// What the main loop was last told to watch.
    watched_fds: Vec<RawFd>,
    watched_timers: Vec<u32>,
    /// The size the view asked its window to take.
    resize: Option<(u32, u32)>,
}

/// `IPlugFrame` and `Linux::IRunLoop` in one object: toolkits ask the frame
/// for the run loop.  One frame serves every editor of a plugin, and what a
/// plugin registers is served until the plugin takes it back, whether an
/// editor is open or not (Surge XT takes its descriptors back when its view
/// is released, not in `removed`).
///
/// No lock is held while a handler's callback or its release runs:
/// handlers register and unregister from inside their callbacks, and a
/// release can run a destructor.
#[derive(Default)]
pub struct Frame {
    state: Mutex<Loop>,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}

fn size(rect: &ViewRect) -> Option<(u32, u32)> {
    let width = u32::try_from(rect.right.checked_sub(rect.left)?).ok()?;
    let height = u32::try_from(rect.bottom.checked_sub(rect.top)?).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, new_size: *mut ViewRect) -> tresult {
        // SAFETY: the plugin passes its live view and a rect, or nulls.
        let passed = unsafe { (ComRef::from_raw(view), new_size.as_ref()) };
        let (Some(view), Some(rect)) = passed else {
            return kInvalidArgument;
        };
        let Some(size) = size(rect) else {
            return kInvalidArgument;
        };
        // The main loop resizes the window on its next turn; the view gets
        // its `onSize` inside this call, as VST3 asks.
        lock(&self.state).resize = Some(size);
        // SAFETY: `view` is live for this call and `new_size` is its rect.
        unsafe { view.onSize(new_size) }
    }
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(
        &self,
        handler: *mut IEventHandler,
        fd: FileDescriptor,
    ) -> tresult {
        // SAFETY: the plugin passes a live handler, or null.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else {
            return kInvalidArgument;
        };
        let handler = handler.to_com_ptr();
        lock(&self.state).fds.push((handler, fd));
        kResultOk
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        // Released when `gone` drops, after the lock.
        let gone: Vec<_> = lock(&self.state)
            .fds
            .extract_if(.., |(h, _)| h.as_ptr() == handler)
            .collect();
        if gone.is_empty() {
            kResultFalse
        } else {
            kResultOk
        }
    }

    unsafe fn registerTimer(
        &self,
        handler: *mut ITimerHandler,
        milliseconds: TimerInterval,
    ) -> tresult {
        // SAFETY: the plugin passes a live handler, or null.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else {
            return kInvalidArgument;
        };
        let (handler, period) = (
            handler.to_com_ptr(),
            Duration::from_millis(milliseconds.max(1)),
        );
        let mut state = lock(&self.state);
        // Never reused, so the main loop cannot mistake a new timer for one
        // it was told to drop.
        state.last_timer = state.last_timer.wrapping_add(1);
        let id = state.last_timer;
        state.timers.push((id, handler, period));
        kResultOk
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        // Released when `gone` drops, after the lock.
        let gone: Vec<_> = lock(&self.state)
            .timers
            .extract_if(.., |(_, h, _)| h.as_ptr() == handler)
            .collect();
        if gone.is_empty() {
            kResultFalse
        } else {
            kResultOk
        }
    }
}

impl Frame {
    /// Tell the main loop what to start and stop watching, and of a resize
    /// the view asked for.  Compared with what it watches now, so something
    /// registered and taken back between two turns never reaches it.
    pub fn sync(&self, host: &mut Host) {
        let mut state = lock(&self.state);
        let state = &mut *state;
        let mut fds: Vec<RawFd> = state.fds.iter().map(|&(_, fd)| fd).collect();
        fds.sort_unstable();
        fds.dedup();
        let timers: Vec<u32> = state.timers.iter().map(|timer| timer.0).collect();
        host.remove_fds
            .extend(state.watched_fds.iter().filter(|fd| !fds.contains(fd)));
        host.add_fds
            .extend(fds.iter().filter(|fd| !state.watched_fds.contains(fd)));
        host.remove_timers.extend(
            state
                .watched_timers
                .iter()
                .filter(|id| !timers.contains(id)),
        );
        host.add_timers.extend(
            state
                .timers
                .iter()
                .filter(|timer| !state.watched_timers.contains(&timer.0))
                .map(|&(id, _, period)| TimerRequest { id, period }),
        );
        state.watched_fds = fds;
        state.watched_timers = timers;
        if let Some(resize) = state.resize.take() {
            host.resize = Some(resize);
        }
    }

    pub fn fd_ready(&self, fd: RawFd) {
        let handlers: Vec<_> = lock(&self.state)
            .fds
            .iter()
            .filter(|&&(_, registered)| registered == fd)
            .map(|(handler, _)| handler.clone())
            .collect();
        for handler in handlers {
            // SAFETY: our own reference keeps the handler alive.
            unsafe { handler.onFDIsSet(fd) };
        }
    }

    pub fn timer(&self, id: u32) {
        let handler = lock(&self.state)
            .timers
            .iter()
            .find(|timer| timer.0 == id)
            .map(|timer| timer.1.clone());
        if let Some(handler) = handler {
            // SAFETY: our own reference keeps the handler alive.
            unsafe { handler.onTimer() };
        }
    }

    pub fn take_resize(&self) -> Option<(u32, u32)> {
        lock(&self.state).resize.take()
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // The plugin is gone.  A handler it never took back may be an object
        // it destroyed whatever our reference says, so what is left is
        // forgotten, never released.
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        std::mem::forget((
            std::mem::take(&mut state.fds),
            std::mem::take(&mut state.timers),
        ));
    }
}

/// A new editor view, if the plugin has one that embeds into an X11 window.
pub fn create(controller: &ComPtr<IEditController>) -> Option<ComPtr<IPlugView>> {
    // SAFETY: the controller is live and used on the main thread;
    // `createView` returns null or one reference, which the `ComPtr` takes.
    unsafe {
        let view = ComPtr::from_raw(controller.createView(kEditor))?;
        (view.isPlatformTypeSupported(kPlatformTypeX11EmbedWindowID) == kResultTrue).then_some(view)
    }
}

fn view_size(view: &ComPtr<IPlugView>) -> Option<(u32, u32)> {
    let mut rect = ViewRect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: the view is live; `rect` is a valid out-pointer.
    (unsafe { view.getSize(&mut rect) } == kResultOk)
        .then(|| size(&rect))
        .flatten()
}

/// Create the editor inside the X11 window `parent`; returns the view and
/// the size it wants.
pub fn open(
    controller: &ComPtr<IEditController>,
    frame: &ComWrapper<Frame>,
    parent: u32,
) -> Result<(ComPtr<IPlugView>, (u32, u32)), String> {
    let view = create(controller).ok_or("the plugin has no editor for X11")?;
    // SAFETY: the view is live and used on the main thread; the frame
    // outlives it (the backend drops the view first); an X11 parent is
    // passed as the window id in the pointer's value.
    let (before, attached) = unsafe {
        view.setFrame(raw(frame));
        let before = view_size(&view);
        let attached = view.attached(
            parent as usize as *mut c_void,
            kPlatformTypeX11EmbedWindowID,
        );
        if attached != kResultOk {
            view.setFrame(std::ptr::null_mut());
        }
        (before, attached)
    };
    if attached != kResultOk {
        return Err(format!("IPlugView::attached failed ({attached})"));
    }
    // What the view asked for while attaching beats its first answer.
    match frame.take_resize().or(before).or_else(|| view_size(&view)) {
        Some(size) => Ok((view, size)),
        None => {
            close(view);
            Err("the plugin's editor reports no size".into())
        }
    }
}

/// Detach the editor from its window and release it.
pub fn close(view: ComPtr<IPlugView>) {
    // SAFETY: the view is live and attached, and used on the main thread.
    unsafe {
        view.setFrame(std::ptr::null_mut());
        view.removed();
    }
}

/// The user gave the window a new size.
pub fn resized(view: &ComPtr<IPlugView>, width: u32, height: u32) {
    let mut rect = ViewRect {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    // SAFETY: the view is live and used on the main thread; `rect` is valid
    // for both calls.
    unsafe {
        if view.canResize() == kResultTrue {
            view.checkSizeConstraint(&mut rect);
            view.onSize(&mut rect);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[derive(Default)]
    struct Counter {
        fd_calls: AtomicU32,
        timer_calls: AtomicU32,
    }

    impl Class for Counter {
        type Interfaces = (IEventHandler, ITimerHandler);
    }

    impl IEventHandlerTrait for Counter {
        unsafe fn onFDIsSet(&self, _fd: FileDescriptor) {
            self.fd_calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl ITimerHandlerTrait for Counter {
        unsafe fn onTimer(&self) {
            self.timer_calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn the_frame_answers_for_the_run_loop_and_back() {
        let frame = ComWrapper::new(Frame::default());
        let as_frame: ComPtr<IPlugFrame> = frame.to_com_ptr().unwrap();
        let as_loop = as_frame
            .cast::<IRunLoop>()
            .expect("frame offers the run loop");
        assert!(as_loop.cast::<IPlugFrame>().is_some());
    }

    #[test]
    fn the_main_loop_hears_only_what_changed_since_its_last_turn() {
        let frame = ComWrapper::new(Frame::default());
        let run_loop: ComPtr<IRunLoop> = frame.to_com_ptr().unwrap();
        let counter = ComWrapper::new(Counter::default());
        let (on_fd, on_timer): (*mut IEventHandler, *mut ITimerHandler) =
            (raw(&counter), raw(&counter));
        // SAFETY: `counter` is a live handler for both interfaces.
        unsafe {
            // One handler on two descriptors, and one timer.
            run_loop.registerEventHandler(on_fd, 5);
            run_loop.registerEventHandler(on_fd, 9);
            run_loop.registerTimer(on_timer, 30);
        }
        let mut host = Host::default();
        frame.sync(&mut host);
        assert_eq!(host.add_fds, [5, 9]);
        let timer = host.add_timers[0];
        assert_eq!(timer.period, Duration::from_millis(30));
        assert!(host.remove_fds.is_empty() && host.remove_timers.is_empty());

        frame.fd_ready(9);
        frame.fd_ready(7);
        frame.timer(timer.id);
        frame.timer(timer.id + 1);
        assert_eq!(counter.fd_calls.load(Ordering::Relaxed), 1);
        assert_eq!(counter.timer_calls.load(Ordering::Relaxed), 1);

        // Nothing new: nothing to tell.
        let mut host = Host::default();
        frame.sync(&mut host);
        assert!(host.add_fds.is_empty() && host.add_timers.is_empty());

        // SAFETY: as above.
        unsafe {
            // Gone and back within one turn is no change; a timer that came
            // and went within one turn never existed.
            assert_eq!(run_loop.unregisterEventHandler(on_fd), kResultOk);
            assert_eq!(run_loop.unregisterEventHandler(on_fd), kResultFalse);
            run_loop.registerEventHandler(on_fd, 9);
            run_loop.registerTimer(on_timer, 10);
            assert_eq!(run_loop.unregisterTimer(on_timer), kResultOk);
        }
        let mut host = Host::default();
        frame.sync(&mut host);
        assert_eq!(host.remove_fds, [5]);
        assert!(host.add_fds.is_empty() && host.add_timers.is_empty());
        assert_eq!(host.remove_timers, [timer.id]);
        frame.timer(timer.id);
        assert_eq!(counter.timer_calls.load(Ordering::Relaxed), 1);
    }
}
