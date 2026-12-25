//! Process memory map: virtual memory areas with demand paging.
//!
//! Stack, heap (brk) and anonymous mmap regions are reserved as areas and
//! filled with zeroed pages on first touch, so a process pays only for the
//! memory it uses, which matters in 8 MB.

use alloc::vec::Vec;
use sbf::vm::{Perm, VmSpace, PAGE_SIZE};
use sunbeam_kernel::vfs::errno::*;

pub const STACK_TOP: usize = sbf::vm::USER_TOP - PAGE_SIZE;
pub const STACK_SIZE: usize = 8 << 20;
/// x86-64: 0x7F00_0000_0000; AArch64 (39-bit): 0x7F_0000_0000.
pub const MMAP_TOP: usize = sbf::vm::USER_TOP - sbf::vm::USER_TOP / 128;
const BRK_MAX: usize = 256 << 20;

#[derive(Clone, Copy, Debug)]
pub struct Vma {
    pub start: usize,
    pub end: usize,
    pub perm: Perm,
}

#[derive(Clone)]
pub struct Mm {
    pub vmas: Vec<Vma>,
    pub brk_start: usize,
    pub brk: usize,
    pub mmap_next: usize,
}

pub fn page_up(x: usize) -> usize {
    (x + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

pub fn page_down(x: usize) -> usize {
    x & !(PAGE_SIZE - 1)
}

impl Mm {
    pub fn new(brk_start: usize) -> Mm {
        let mut m = Mm { vmas: Vec::new(), brk_start, brk: brk_start, mmap_next: MMAP_TOP };
        m.add(STACK_TOP - STACK_SIZE, STACK_TOP, Perm::RW);
        m
    }

    pub fn find(&self, addr: usize) -> Option<&Vma> {
        self.vmas.iter().find(|v| v.start <= addr && addr < v.end)
    }

    pub fn add(&mut self, start: usize, end: usize, perm: Perm) {
        if end > start {
            self.vmas.push(Vma { start, end, perm });
        }
    }

    /// Removes [start, end) from the area list, splitting areas.
    pub fn remove(&mut self, start: usize, end: usize) {
        let mut out = Vec::new();
        for v in self.vmas.drain(..) {
            if v.end <= start || v.start >= end {
                out.push(v);
                continue;
            }
            if v.start < start {
                out.push(Vma { start: v.start, end: start, perm: v.perm });
            }
            if v.end > end {
                out.push(Vma { start: end, end: v.end, perm: v.perm });
            }
        }
        self.vmas = out;
    }

    pub fn overlaps(&self, start: usize, end: usize) -> bool {
        self.vmas.iter().any(|v| v.start < end && start < v.end)
    }

    /// Handles a fault by mapping a zeroed page inside an area.
    pub fn fault(&mut self, space: &mut VmSpace, addr: usize, write: bool) -> bool {
        let Some(v) = self.find(addr).copied() else { return false };
        if write && !v.perm.write {
            return false;
        }
        let page = page_down(addr);
        if space.perm_at(page).is_some() {
            // present: a copy-on-write page, or a protection violation
            return write && space.own(page, false) == Ok(true);
        }
        space.map_zeroed(page, PAGE_SIZE, v.perm).is_ok()
    }

    pub fn brk(&mut self, space: &mut VmSpace, new: usize) -> usize {
        if new < self.brk_start || new > self.brk_start + BRK_MAX {
            return self.brk;
        }
        let (old_end, new_end) = (page_up(self.brk), page_up(new));
        if new_end > old_end {
            if self.overlaps(old_end, new_end) {
                return self.brk;
            }
            self.add(old_end, new_end, Perm::RW);
        } else if new_end < old_end {
            self.remove(new_end, old_end);
            space.unmap(new_end, old_end - new_end);
        }
        self.brk = new;
        new
    }

    /// Picks an address for a new mapping (top-down), or validates a hint.
    pub fn place(&mut self, hint: usize, len: usize, fixed: bool) -> Result<usize, Errno> {
        if fixed {
            if hint % PAGE_SIZE != 0 || hint == 0 || hint + len > STACK_TOP - STACK_SIZE {
                return Err(EINVAL);
            }
            return Ok(hint);
        }
        let mut addr = self.mmap_next.checked_sub(len).ok_or(ENOMEM)?;
        while self.overlaps(addr, addr + len) {
            addr = addr.checked_sub(len).ok_or(ENOMEM)?;
        }
        if addr < page_up(self.brk) + BRK_MAX {
            return Err(ENOMEM);
        }
        self.mmap_next = addr;
        Ok(addr)
    }

    pub fn protect(&mut self, space: &mut VmSpace, start: usize, end: usize, perm: Perm) -> Result<(), Errno> {
        let parts: Vec<Vma> = self.vmas.iter().filter(|v| v.start < end && start < v.end).copied().collect();
        if parts.is_empty() {
            return Err(ENOMEM);
        }
        self.remove(start, end);
        for v in parts {
            self.add(v.start.max(start), v.end.min(end), perm);
        }
        space.protect(start, end - start, perm).map_err(|_| ENOMEM)
    }
}
