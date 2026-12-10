//! Physical frame allocator.
//!
//! Soundness obligation (spec 3.1): a frame has exactly one owner, and
//! freed frames are never reachable. Ownership is the non-Clone
//! [`Segment`]; dropping it is the only way to free frames. A free of a
//! frame not marked used panics (double-free detection).
//!
//! The bitmap costs 1 bit per 4 KiB frame (256 bytes for 8 MiB) and is
//! placed in RAM found at boot, not in a fixed static.
//! Planned: SPARK implementation + proof (roadmap phase 0 exit criterion).

use super::MAX_PHYS;
use crate::platform::{self, MemKind};
use crate::sync::SpinLock;

pub const FRAME_SIZE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Heap = 0,
    Stack = 1,
    Other = 2,
}

/// An owned run of physically contiguous, zeroed frames.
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

    /// Gives up ownership without freeing (heap growth). OXF-internal.
    pub(crate) fn leak(self) -> (usize, usize) {
        let r = (self.start, self.frames);
        core::mem::forget(self);
        r
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        if let Some(bm) = FRAMES.lock().as_mut() {
            bm.release(self.start / FRAME_SIZE, self.frames, self.purpose);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    /// Frames of usable RAM under management (incl. kernel image).
    pub managed: usize,
    pub free: usize,
    pub kernel_image: usize,
    pub metadata: usize,
    pub heap: usize,
    pub stacks: usize,
    pub other: usize,
}

struct Bitmap {
    base: usize,
    nframes: usize,
    stats: FrameStats,
    hint: usize,
}

static FRAMES: SpinLock<Option<Bitmap>> = SpinLock::new(None);

impl Bitmap {
    fn byte(&mut self, frame: usize) -> &mut u8 {
        assert!(frame < self.nframes);
        // SAFETY: [base, base + nframes/8] was reserved for the bitmap in
        // init(), is identity-mapped RAM, and is only reached through the
        // FRAMES lock, so this &mut is unique.
        unsafe { &mut *((self.base + frame / 8) as *mut u8) }
    }

    fn used(&mut self, f: usize) -> bool {
        *self.byte(f) & (1 << (f % 8)) != 0
    }

    fn set(&mut self, f: usize, used: bool) {
        let bit = 1 << (f % 8);
        let b = self.byte(f);
        if used { *b |= bit } else { *b &= !bit }
    }

    fn counter(&mut self, p: Purpose) -> &mut usize {
        match p {
            Purpose::Heap => &mut self.stats.heap,
            Purpose::Stack => &mut self.stats.stacks,
            Purpose::Other => &mut self.stats.other,
        }
    }

    /// First-fit search for `n` contiguous free frames.
    fn take(&mut self, n: usize, p: Purpose) -> Option<usize> {
        let scan = |bm: &mut Bitmap, from: usize, to: usize| -> Option<usize> {
            let mut run = 0;
            for f in from..to {
                if bm.used(f) {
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
        let hint = self.hint;
        let start = scan(self, hint.max(1), self.nframes).or_else(|| scan(self, 1, self.nframes))?;
        for f in start..start + n {
            self.set(f, true);
        }
        self.stats.free -= n;
        *self.counter(p) += n;
        self.hint = start + n;
        Some(start)
    }

    fn release(&mut self, start: usize, n: usize, p: Purpose) {
        for f in start..start + n {
            assert!(self.used(f), "double free of frame {:#x}", f * FRAME_SIZE);
            self.set(f, false);
        }
        self.stats.free += n;
        *self.counter(p) -= n;
        self.hint = self.hint.min(start);
    }

    /// Marks [start, end) used; returns how many frames were free before.
    fn reserve(&mut self, start: usize, end: usize) -> usize {
        let mut n = 0;
        let first = start / FRAME_SIZE;
        let last = end.div_ceil(FRAME_SIZE).min(self.nframes);
        for f in first..last {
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

pub(crate) fn init() {
    let (kstart, kend) = super::kernel_image();
    let bm = platform::with_memory_map(|regions| {
        let usable = || regions.iter().filter(|r| r.kind == MemKind::Usable);
        let top = usable().map(|r| r.base + r.len).max().unwrap_or(0).min(MAX_PHYS);
        let nframes = (top / FRAME_SIZE as u64) as usize;
        let meta_bytes = nframes.div_ceil(8);
        let meta_len = align_up(meta_bytes as u64, FRAME_SIZE as u64);

        // Place the bitmap in the first usable gap above the kernel image.
        let base = usable()
            .find_map(|r| {
                let s = align_up(r.base.max(kend as u64), FRAME_SIZE as u64);
                let e = (r.base + r.len).min(top) & !(FRAME_SIZE as u64 - 1);
                (e > s && e - s >= meta_len).then_some(s as usize)
            })
            .expect("no RAM for the frame bitmap");

        // SAFETY: [base, base+meta_len) is usable RAM above the kernel image,
        // inside the identity map, and owned by nobody yet.
        unsafe { core::ptr::write_bytes(base as *mut u8, 0xFF, meta_len as usize) };

        let mut bm = Bitmap { base, nframes, stats: FrameStats::default(), hint: 1 };
        for r in usable() {
            let s = align_up(r.base, FRAME_SIZE as u64) / FRAME_SIZE as u64;
            let e = (r.base + r.len).min(top) / FRAME_SIZE as u64;
            for f in s.max(1)..e {
                bm.set(f as usize, false);
                bm.stats.free += 1;
            }
        }
        bm.stats.managed = bm.stats.free;
        bm.stats.kernel_image = bm.reserve(kstart, kend);
        bm.stats.metadata = bm.reserve(base, base + meta_len as usize);
        bm.hint = 1;
        bm
    });
    *FRAMES.lock() = Some(bm);
}

/// Allocates `frames` contiguous zeroed frames.
pub fn alloc_segment(frames: usize, purpose: Purpose) -> Option<Segment> {
    if frames == 0 {
        return None;
    }
    let start = FRAMES.lock().as_mut()?.take(frames, purpose)? * FRAME_SIZE;
    // SAFETY: the frames were just marked used for us alone and are
    // identity-mapped RAM (below MAX_PHYS). Zeroing on allocation keeps
    // boot fast (no up-front clearing) and leaks no stale data.
    unsafe { core::ptr::write_bytes(start as *mut u8, 0, frames * FRAME_SIZE) };
    Some(Segment { start, frames, purpose })
}

pub fn stats() -> FrameStats {
    FRAMES.lock().as_ref().map(|b| b.stats).unwrap_or_default()
}
