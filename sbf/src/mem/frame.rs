//! Physical frame allocator.
//!
//! Soundness obligation (spec 3.1): a frame has exactly one owner, and
//! freed frames are never reachable. Ownership is the non-Clone
//! [`Segment`]; dropping it is the only way to free frames. Freeing a
//! frame that is not marked used panics (double-free detection).
//!
//! The bitmap covers only `[lowest RAM, highest RAM)`, one bit per frame
//! (4 KiB frames on Sunbeam, 1 KiB on Sunbeam-M), placed in free RAM at boot:
//! 256 bytes for 8 MiB.
//! Planned: SPARK implementation + proof (phase 0 exit criterion).

use crate::platform::{self, MemKind};
use crate::sync::SpinLock;
use crate::{arch, profile};

pub const FRAME_SIZE: usize = profile::FRAME_SIZE;
const FS: u64 = FRAME_SIZE as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Heap = 0,
    Stack = 1,
    Other = 2,
}

/// An owned run of physically contiguous, zeroed frames. `start()` is a
/// physical address.
pub struct Segment {
    start: usize,
    frames: usize,
    purpose: Purpose,
}

impl Segment {
    pub fn start(&self) -> usize {
        self.start
    }
    pub fn frames(&self) -> usize {
        self.frames
    }
    pub fn len(&self) -> usize {
        self.frames * FRAME_SIZE
    }
    pub fn is_empty(&self) -> bool {
        self.frames == 0
    }
    pub fn end(&self) -> usize {
        self.start + self.len()
    }

    /// Kernel virtual address of the first byte (direct map).
    pub(crate) fn kaddr(&self) -> usize {
        super::phys_to_virt(self.start)
    }

    /// Gives up ownership without freeing (heap growth). SBF-internal.
    pub(crate) fn leak(self) -> (usize, usize) {
        let r = (self.start, self.frames);
        core::mem::forget(self);
        r
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        if let Some(bm) = FRAMES.lock().as_mut() {
            bm.release(self.start, self.frames, self.purpose);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    /// Frames of usable RAM under management (incl. kernel image).
    pub managed: usize,
    pub free: usize,
    pub kernel_image: usize,
    /// The frame bitmap itself.
    pub metadata: usize,
    /// Usable RAM the firmware asked us to keep out of (e.g. OpenSBI).
    pub firmware: usize,
    pub heap: usize,
    pub stacks: usize,
    pub other: usize,
}

struct Bitmap {
    map: usize,       // address of the bitmap bytes
    base: u64,        // physical address of frame index 0
    nframes: usize,
    stats: FrameStats,
    hint: usize,
}

static FRAMES: SpinLock<Option<Bitmap>> = SpinLock::new(None);

impl Bitmap {
    fn byte(&mut self, i: usize) -> &mut u8 {
        assert!(i < self.nframes);
        // SAFETY: [map, map + nframes/8] was reserved for the bitmap in
        // init(), is mapped RAM, and is only reached through the FRAMES
        // lock, so this &mut is unique.
        unsafe { &mut *(super::phys_to_virt(self.map + i / 8) as *mut u8) }
    }

    fn used(&mut self, i: usize) -> bool {
        *self.byte(i) & (1 << (i % 8)) != 0
    }

    fn set(&mut self, i: usize, used: bool) {
        let bit = 1 << (i % 8);
        let b = self.byte(i);
        if used { *b |= bit } else { *b &= !bit }
    }

    fn counter(&mut self, p: Purpose) -> &mut usize {
        match p {
            Purpose::Heap => &mut self.stats.heap,
            Purpose::Stack => &mut self.stats.stacks,
            Purpose::Other => &mut self.stats.other,
        }
    }

    fn index(&self, addr: usize) -> usize {
        ((addr as u64 - self.base) / FS) as usize
    }

    fn addr(&self, i: usize) -> usize {
        (self.base + i as u64 * FS) as usize
    }

    /// First-fit search for `n` contiguous free frames; returns an address.
    /// First fit of `n` free frames whose first address is a multiple of
    /// `align` bytes (a power of two; FRAME_SIZE or less means any).
    fn take(&mut self, n: usize, p: Purpose, align: usize) -> Option<usize> {
        let scan = |bm: &mut Bitmap, from: usize, to: usize| -> Option<usize> {
            let mut run = 0;
            for f in from..to {
                if bm.used(f) || (run == 0 && bm.addr(f) % align != 0) {
                    run = 0;
                } else {
                    run += 1;
                    if run == n {
                        return Some(f + 1 - n);
                    }
                }
            }
            None
        };
        let (hint, total) = (self.hint, self.nframes);
        let start = scan(self, hint, total).or_else(|| scan(self, 0, total))?;
        for f in start..start + n {
            self.set(f, true);
        }
        self.stats.free -= n;
        *self.counter(p) += n;
        self.hint = start + n;
        Some(self.addr(start))
    }

    fn release(&mut self, addr: usize, n: usize, p: Purpose) {
        let start = self.index(addr);
        for f in start..start + n {
            assert!(self.used(f), "double free of frame {:#x}", self.addr(f));
            self.set(f, false);
        }
        self.stats.free += n;
        *self.counter(p) -= n;
        self.hint = self.hint.min(start);
    }

    /// Marks [start, end) used; returns how many frames were free before.
    fn reserve(&mut self, start: u64, end: u64) -> usize {
        let top = self.base + self.nframes as u64 * FS;
        let (s, e) = (start.max(self.base), end.min(top));
        if s >= e {
            return 0;
        }
        let mut n = 0;
        for f in ((s - self.base) / FS) as usize..(e - self.base).div_ceil(FS) as usize {
            if !self.used(f) {
                self.set(f, true);
                n += 1;
            }
        }
        self.stats.free -= n;
        n
    }
}

const fn align_up(x: u64, a: u64) -> u64 {
    (x + a - 1) & !(a - 1)
}

fn overlaps(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

pub(crate) fn init() {
    let (kstart, kend) = super::kernel_image();
    let kernel = (kstart as u64, kend as u64);
    let mut reserved = [(0u64, 0u64); platform::MAX_RESERVED];
    let nres = platform::with_reserved(|r| {
        for (i, &(b, l)) in r.iter().enumerate() {
            reserved[i] = (b, b + l);
        }
        r.len()
    });
    let reserved = &reserved[..nres];

    let bm = platform::with_memory_map(|regions| {
        let usable = || regions.iter().filter(|r| r.kind == MemKind::Usable);
        let lo = usable().map(|r| r.base).min().unwrap_or(0) & !(FS - 1);
        let hi = usable().map(|r| r.base + r.len).max().unwrap_or(0).min(arch::MAX_PHYS);
        let nframes = ((hi.saturating_sub(lo)) / FS) as usize;
        let map_len = align_up(nframes.div_ceil(8) as u64, FS);

        // Place the bitmap in the first usable gap that avoids the kernel
        // and every firmware-reserved range.
        let map = usable()
            .find_map(|r| {
                let mut s = align_up(r.base.max(FS), FS);
                let e = (r.base + r.len).min(hi) & !(FS - 1);
                while s + map_len <= e {
                    let cand = (s, s + map_len);
                    match core::iter::once(kernel).chain(reserved.iter().copied()).find(|&x| overlaps(cand, x)) {
                        Some(x) => s = align_up(x.1, FS),
                        None => return Some(s as usize),
                    }
                }
                None
            })
            .expect("no RAM for the frame bitmap");

        // SAFETY: [map, map+map_len) is usable RAM inside the kernel's
        // mapping that overlaps neither the kernel nor any reserved range,
        // and nothing owns it yet.
        unsafe { core::ptr::write_bytes(super::phys_to_virt(map) as *mut u8, 0xFF, map_len as usize) };

        let mut bm = Bitmap { map, base: lo, nframes, stats: FrameStats::default(), hint: 0 };
        for r in usable() {
            let s = align_up(r.base, FS).max(FS); // never hand out address 0
            let e = (r.base + r.len).min(hi) & !(FS - 1);
            let mut a = s;
            while a < e {
                let i = ((a - lo) / FS) as usize;
                if bm.used(i) {
                    bm.set(i, false);
                    bm.stats.free += 1;
                }
                a += FS;
            }
        }
        bm.stats.managed = bm.stats.free;
        bm.stats.kernel_image = bm.reserve(kernel.0, kernel.1);
        bm.stats.metadata = bm.reserve(map as u64, map as u64 + map_len);
        for &(s, e) in reserved {
            bm.stats.firmware += bm.reserve(s, e);
        }
        bm
    });
    *FRAMES.lock() = Some(bm);
}

/// Gives a firmware-reserved range back (boot modules after use).
pub(crate) fn unreserve(start: u64, end: u64) {
    if let Some(bm) = FRAMES.lock().as_mut() {
        let first = start.div_ceil(FS).max(bm.base / FS);
        let last = (end / FS).min(bm.base / FS + bm.nframes as u64);
        for f in first..last {
            let i = (f - bm.base / FS) as usize;
            if bm.used(i) {
                bm.set(i, false);
                bm.stats.free += 1;
                bm.stats.firmware = bm.stats.firmware.saturating_sub(1);
            }
        }
    }
}

/// Allocates `frames` contiguous zeroed frames.
pub fn alloc_segment(frames: usize, purpose: Purpose) -> Option<Segment> {
    alloc_segment_aligned(frames, FRAME_SIZE, purpose)
}

/// Allocates `frames` contiguous zeroed frames starting at a multiple of
/// `align` bytes (a power of two).
pub fn alloc_segment_aligned(frames: usize, align: usize, purpose: Purpose) -> Option<Segment> {
    if frames == 0 || !align.is_power_of_two() {
        return None;
    }
    let start = FRAMES.lock().as_mut()?.take(frames, purpose, align)?;
    // SAFETY: the frames were just marked used for us alone and are mapped
    // RAM (below MAX_PHYS). Zeroing on allocation keeps boot fast and leaks
    // no stale data.
    unsafe { core::ptr::write_bytes(super::phys_to_virt(start) as *mut u8, 0, frames * FRAME_SIZE) };
    Some(Segment { start, frames, purpose })
}

pub fn stats() -> FrameStats {
    FRAMES.lock().as_ref().map(|b| b.stats).unwrap_or_default()
}
