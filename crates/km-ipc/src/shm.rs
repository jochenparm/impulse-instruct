//! The shared-memory block of one plugin chain.
//!
//! A chain runs one strip's MIDI effects, instrument and audio inserts in
//! series. The app and every helper of the chain map the same
//! sealed memfd.  Control words are atomics; audio, events and transport are
//! plain data whose exclusive access is guaranteed by the cycle protocol in
//! [`crate::handover`], not by the type system — hence the raw pointers.

use std::cell::UnsafeCell;
use std::io;
use std::ops::Deref;
use std::os::fd::{AsFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, fstat, ftruncate, memfd_create};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

/// "KMC1".
pub const MAGIC: u32 = 0x4B4D_4331;
/// Bumped on any change to the structs below; both sides must agree.
pub const LAYOUT: u32 = 4;

/// Largest block a chain can carry; larger device callbacks are split.
pub const MAX_FRAMES: usize = 2048;
/// Longest chain: one instrument plus seven inserts.
pub const MAX_STAGES: usize = 8;
/// Timed events one producer can send to a stage in one block.
pub const MAX_EVENTS: usize = 1024;
/// An upstream MIDI effect and the app each have a full block's budget.
pub const MAX_STAGE_EVENTS: usize = 2 * MAX_EVENTS;
/// `Stage::next` value of the last stage: wake the app instead of a stage.
pub const TAIL: u32 = u32::MAX;

pub const EV_NOTE_ON: u16 = 1;
pub const EV_NOTE_OFF: u16 = 2;
/// `id` = parameter id, `value` = plain value.
pub const EV_PARAM: u16 = 3;
/// `key` = controller number, `value` = 0..1.
pub const EV_CC: u16 = 4;
/// `value` = -1..1.
pub const EV_PITCH_BEND: u16 = 5;
/// `value` = channel pressure, 0..1.
pub const EV_CHANNEL_PRESSURE: u16 = 6;
/// `key` = MIDI note, `value` = pressure, 0..1.
pub const EV_POLY_PRESSURE: u16 = 7;
/// `value` = zero-based MIDI program number, an integer in 0..=127.
pub const EV_PROGRAM_CHANGE: u16 = 8;

/// One timed event inside a block.  `offset` is in frames from block start.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Event {
    pub offset: u32,
    pub kind: u16,
    pub chan: u8,
    pub key: u8,
    pub id: u32,
    pub value: f64,
}

/// All Notes Off, held pedals and pitch bend precede individual key releases.
/// An instrument may understand notes without supporting MIDI controllers.
pub const RESET_CONTROLS: usize = 6;

pub fn release_channel(chan: u8, mut keys: u128) -> impl Iterator<Item = Event> {
    let controls = [123, 64, 66, 67, 69].map(|key| Event {
        kind: EV_CC,
        chan,
        key,
        ..Event::default()
    });
    let bend = Event {
        kind: EV_PITCH_BEND,
        chan,
        ..Event::default()
    };
    controls
        .into_iter()
        .chain([bend])
        .chain(std::iter::from_fn(move || {
            if keys == 0 {
                return None;
            }
            let key = keys.trailing_zeros() as u8;
            keys &= keys - 1;
            Some(Event {
                kind: EV_NOTE_OFF,
                chan,
                key,
                ..Event::default()
            })
        }))
}

pub const TRANSPORT_PLAYING: u32 = 1;

/// Transport for the block about to run.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Transport {
    pub flags: u32,
    /// Frames in this block (≤ `MAX_FRAMES`).
    pub frames: u32,
    pub sample_pos: i64,
    pub tempo: f64,
    /// Position in quarter notes.
    pub beat: f64,
    /// Quarter-note position of the current bar's start.
    pub bar_beat: f64,
    /// Number of the current bar, counted from 0.
    pub bar: i32,
    pub sig_num: u16,
    pub sig_den: u16,
}

/// One plugin's slot in the chain.
#[repr(C, align(64))]
pub struct Stage {
    /// Cycle number to run.  The futex this stage's audio thread sleeps on.
    pub go: AtomicU32,
    /// Last cycle this stage finished.
    pub done: AtomicU32,
    /// Stage to wake afterwards, or [`TAIL`].  Written by the app only while
    /// the chain is idle.
    pub next: AtomicU32,
    /// Index (0 or 1) of the stereo buffer this stage reads; it writes the
    /// other one.
    pub io: AtomicU32,
    /// Monotonic time the stage woke for its last cycle (load meter).
    pub woken_ns: AtomicU64,
    /// Monotonic time the stage finished its last cycle.
    pub done_ns: AtomicU64,
    /// Valid entries in the event buffer for this cycle.
    pub n_in: AtomicU32,
    /// One for MIDI effects whose output feeds the next stage, zero otherwise.
    pub midi_effect: AtomicU32,
    /// Begin a new MIDI path, releasing any channels used by the old one.
    pub reset_notes: AtomicU32,
    ev_in: UnsafeCell<[Event; MAX_STAGE_EVENTS]>,
    key: UnsafeCell<[[f32; MAX_FRAMES]; 2]>,
}

impl Stage {
    /// Stereo sidechain. The app supplies audio or silence before dispatch.
    /// Each insert needs its own buffer, independent of the main ping-pong pair.
    pub fn key_ptr(&self) -> *mut [[f32; MAX_FRAMES]; 2] {
        self.key.get()
    }

    /// The app writes while idle. A preceding MIDI effect can merge its
    /// output before waking this stage. Only then does the stage read it.
    pub fn events_ptr(&self) -> *mut [Event; MAX_STAGE_EVENTS] {
        self.ev_in.get()
    }
}

/// The whole mapped block.  All-zero bytes are a valid (unconfigured) value,
/// which is what a fresh memfd contains.
#[repr(C)]
pub struct ChainShm {
    pub magic: AtomicU32,
    pub layout: AtomicU32,
    /// Last cycle the whole chain finished.  The futex the app sleeps on.
    pub done: AtomicU32,
    transport: UnsafeCell<Transport>,
    pub stages: [Stage; MAX_STAGES],
    buf: UnsafeCell<[[[f32; MAX_FRAMES]; 2]; 2]>,
}

// SAFETY: every non-atomic field is only touched by the one party the cycle
// protocol makes its owner at that moment (see `handover`).
unsafe impl Sync for ChainShm {}

impl ChainShm {
    /// Written by the app while the chain is idle, read by running stages.
    pub fn transport_ptr(&self) -> *mut Transport {
        self.transport.get()
    }

    /// Stereo buffer `index` (0 or 1) as `[left, right]`.
    pub fn buffer_ptr(&self, index: usize) -> *mut [[f32; MAX_FRAMES]; 2] {
        // SAFETY: `index & 1` is in bounds of the two-element array.
        unsafe { (self.buf.get() as *mut [[f32; MAX_FRAMES]; 2]).add(index & 1) }
    }
}

/// A mapping of a chain's memfd.  Unmaps on drop.
pub struct Chain {
    ptr: NonNull<ChainShm>,
}

// SAFETY: the mapping is plain shared memory; see `ChainShm: Sync`.
unsafe impl Send for Chain {}
unsafe impl Sync for Chain {}

const SIZE: usize = std::mem::size_of::<ChainShm>();

impl Chain {
    /// Create a chain: a sealed memfd of exactly the right size, mapped and
    /// stamped.  The fd is what helpers receive over the control socket.
    pub fn create() -> io::Result<(Chain, OwnedFd)> {
        let fd = memfd_create("km-chain", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
        ftruncate(&fd, SIZE as u64)?;
        // A peer that could shrink the file would turn our reads into SIGBUS.
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
        let chain = Chain::map(&fd)?;
        for stage in &chain.stages {
            stage.next.store(TAIL, Ordering::Relaxed);
        }
        chain.layout.store(LAYOUT, Ordering::Relaxed);
        chain.magic.store(MAGIC, Ordering::Release);
        Ok((chain, fd))
    }

    /// Map a chain received from the app.  Refuses anything that is not a
    /// chain of this layout.
    pub fn open(fd: impl AsFd) -> io::Result<Chain> {
        let chain = Chain::map(fd)?;
        let (magic, layout) = (
            chain.magic.load(Ordering::Acquire),
            chain.layout.load(Ordering::Relaxed),
        );
        if magic != MAGIC || layout != LAYOUT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("not a chain of layout {LAYOUT} (magic {magic:#x}, layout {layout})"),
            ));
        }
        Ok(chain)
    }

    fn map(fd: impl AsFd) -> io::Result<Chain> {
        let size = fstat(&fd)?.st_size;
        if size != SIZE as i64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("chain memory is {size} bytes, expected {SIZE}"),
            ));
        }
        // SAFETY: a fresh shared mapping of a file we just size-checked; no
        // existing memory is replaced.
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                SIZE,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };
        Ok(Chain {
            ptr: NonNull::new(ptr.cast()).expect("mmap returned null"),
        })
    }
}

impl Deref for Chain {
    type Target = ChainShm;
    fn deref(&self) -> &ChainShm {
        // SAFETY: the mapping is live until drop, page-aligned and SIZE long.
        unsafe { self.ptr.as_ref() }
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly what `map` mapped.
        let _ = unsafe { munmap(self.ptr.as_ptr().cast(), SIZE) };
    }
}
