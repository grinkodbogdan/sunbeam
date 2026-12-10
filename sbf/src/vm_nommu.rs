//! User memory without an MMU (Sunbeam-M).
//!
//! A user address space is a set of regions: physically contiguous runs of
//! frames, at their physical addresses (there is no translation, so a user
//! pointer is a physical address). The kernel picks every address:
//! [`VmSpace::alloc`] returns where the memory is. There is no demand
//! paging and no copy-on-write; `fork` cannot exist, and `vfork` shares the
//! parent's regions with [`VmSpace::share`].
//!
//! Soundness obligations: user code can reach only the regions of the
//! space it runs in (the arch backend programs them into PMP/MPU before
//! every entry, and nothing else is accessible), and a region is never
//! freed while a space that maps it lives (regions are reference-counted
//! segments). Kernel code never dereferences user pointers: `read`/`write`
//! check that the whole range lies in the space's regions first.

use crate::mem::frame::{self, Purpose, Segment, FRAME_SIZE};
use crate::mem::phys_to_virt;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;

/// The Linux page size programs see (mmap granularity, AT_PAGESZ). Regions
/// themselves are allocated in frames (1 KiB on Sunbeam-M).
pub const PAGE_SIZE: usize = 4096;
/// Whether user address spaces are translated (always false here).
pub const MMU: bool = false;
/// The most separately protected runs a space may have (PMP TOR pairs).
pub const MAX_RUNS: usize = crate::arch::user::MAX_RUNS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perm {
    pub write: bool,
    pub exec: bool,
}

impl Perm {
    pub const R: Perm = Perm { write: false, exec: false };
    pub const RW: Perm = Perm { write: true, exec: false };
    pub const RX: Perm = Perm { write: false, exec: true };
    pub const RWX: Perm = Perm { write: true, exec: true };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmError {
    OutOfMemory,
    AlreadyMapped,
    NotMapped,
    PermissionDenied,
    BadAddress,
    /// The protection unit has no slot left for another region.
    TooManyRegions,
}

/// Immutable file contents in one contiguous run of frames, readable by
/// the kernel (the RAM file system keeps file data this way).
pub struct SharedFrames {
    seg: Option<Segment>,
    len: usize,
}

impl SharedFrames {
    pub fn from_bytes(data: &[u8]) -> Result<Arc<SharedFrames>, VmError> {
        let seg = if data.is_empty() {
            None
        } else {
            let s = frame::alloc_segment(data.len().div_ceil(FRAME_SIZE), Purpose::Other).ok_or(VmError::OutOfMemory)?;
            // SAFETY: the segment is freshly allocated, owned by us and at
            // least data.len() bytes long.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), s.kaddr() as *mut u8, data.len()) };
            Some(s)
        };
        Ok(Arc::new(SharedFrames { seg, len: data.len() }))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Length in Linux pages.
    pub fn pages(&self) -> usize {
        self.len.div_ceil(PAGE_SIZE)
    }

    /// Copies bytes from `offset`; returns how many were copied.
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        let Some(seg) = &self.seg else { return 0 };
        if offset >= self.len {
            return 0;
        }
        let n = buf.len().min(self.len - offset);
        // SAFETY: the segment is owned by self and immutable after creation;
        // offset + n <= len <= segment length.
        unsafe { core::ptr::copy_nonoverlapping((seg.kaddr() + offset) as *const u8, buf.as_mut_ptr(), n) };
        n
    }
}

#[derive(Clone)]
struct Region {
    seg: Arc<Segment>,
    perm: Perm,
}

/// One user address space: regions keyed by start address.
pub struct VmSpace {
    regions: BTreeMap<usize, Region>,
}

impl VmSpace {
    pub fn new() -> Result<VmSpace, VmError> {
        Ok(VmSpace { regions: BTreeMap::new() })
    }

    /// Protection runs: adjacent regions with equal permissions merged.
    /// (start, end, read, write, exec), ascending.
    pub fn runs(&self) -> impl Iterator<Item = (usize, usize, bool, bool, bool)> + '_ {
        let mut it = self.regions.values().peekable();
        core::iter::from_fn(move || {
            let r = it.next()?;
            let (start, mut end, perm) = (r.seg.start(), r.seg.end(), r.perm);
            while let Some(n) = it.peek() {
                if n.seg.start() != end || n.perm != perm {
                    break;
                }
                end = n.seg.end();
                it.next();
            }
            Some((start, end, true, perm.write, perm.exec))
        })
    }

    /// Allocates `len` zeroed bytes (rounded up to frames) at a
    /// page-aligned address, which it returns. Fails rather than leave the region unprotected when the
    /// protection unit is full.
    pub fn alloc(&mut self, len: usize, perm: Perm) -> Result<usize, VmError> {
        if len == 0 {
            return Err(VmError::BadAddress);
        }
        // Page-aligned like Linux mappings (C libraries rely on it).
        let seg = frame::alloc_segment_aligned(len.div_ceil(FRAME_SIZE), PAGE_SIZE, Purpose::Other)
            .ok_or(VmError::OutOfMemory)?;
        let start = seg.start();
        self.regions.insert(start, Region { seg: Arc::new(seg), perm });
        if self.runs().count() > MAX_RUNS {
            self.regions.remove(&start);
            return Err(VmError::TooManyRegions);
        }
        Ok(start)
    }

    /// The region containing `va`: (start, end, perm).
    pub fn region(&self, va: usize) -> Option<(usize, usize, Perm)> {
        let (_, r) = self.regions.range(..=va).next_back()?;
        (va < r.seg.end()).then(|| (r.seg.start(), r.seg.end(), r.perm))
    }

    /// Frees the region starting at `va` (whole regions only).
    pub fn free(&mut self, va: usize) -> Result<(), VmError> {
        self.regions.remove(&va).map(|_| ()).ok_or(VmError::NotMapped)
    }

    /// Changes the permissions of the regions inside `[va, va + len)`.
    pub fn protect(&mut self, va: usize, len: usize, perm: Perm) -> Result<(), VmError> {
        let end = va.checked_add(len).ok_or(VmError::BadAddress)?;
        let mut found = false;
        for r in self.regions.values_mut().filter(|r| r.seg.start() < end && va < r.seg.end()) {
            r.perm = perm;
            found = true;
        }
        if found { Ok(()) } else { Err(VmError::NotMapped) }
    }

    pub fn perm_at(&self, va: usize) -> Option<Perm> {
        self.region(va).map(|r| r.2)
    }

    /// Kernel address of `[va, va + len)` if it lies in mapped regions
    /// (allowed to span adjacent ones) and, for writes, all are writable.
    fn check(&self, va: usize, len: usize, write: bool) -> Result<usize, VmError> {
        let end = va.checked_add(len).ok_or(VmError::BadAddress)?;
        let mut a = va;
        while a < end {
            let (_, e, p) = self.region(a).ok_or(VmError::NotMapped)?;
            if write && !p.write {
                return Err(VmError::PermissionDenied);
            }
            a = e;
        }
        Ok(phys_to_virt(va))
    }

    /// Copies from user memory.
    pub fn read(&self, va: usize, buf: &mut [u8]) -> Result<(), VmError> {
        let k = self.check(va, buf.len(), false)?;
        // SAFETY: [va, va + len) lies in frames this space holds (checked).
        unsafe { core::ptr::copy_nonoverlapping(k as *const u8, buf.as_mut_ptr(), buf.len()) };
        Ok(())
    }

    /// Copies into user memory (the regions must be writable).
    pub fn write(&mut self, va: usize, data: &[u8]) -> Result<(), VmError> {
        let k = self.check(va, data.len(), true)?;
        // SAFETY: [va, va + len) lies in writable frames this space holds
        // (checked); `&mut self` keeps the regions alive.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), k as *mut u8, data.len()) };
        Ok(())
    }

    /// The same regions, for vfork(): parent and child share memory until
    /// the child execs or exits (the parent does not run meanwhile).
    pub fn share(&self) -> VmSpace {
        VmSpace { regions: self.regions.clone() }
    }

    /// (private, shared) bytes, in Linux pages rounded up.
    pub fn resident(&self) -> (usize, usize) {
        let (mut own, mut shared) = (0usize, 0usize);
        for r in self.regions.values() {
            if Arc::strong_count(&r.seg) == 1 {
                own += r.seg.len();
            } else {
                shared += r.seg.len();
            }
        }
        (own.div_ceil(PAGE_SIZE), shared.div_ceil(PAGE_SIZE))
    }
}
