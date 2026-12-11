//! Process memory without an MMU (micro personality, Sunbeam-M).
//!
//! Every area is a whole SBF region at a kernel-chosen physical address:
//! the program image (with its stack and the signal trampoline in the same
//! region, so a process starts with one protection run), and one region
//! per anonymous or file mmap. Nothing is demand-paged. As on Linux
//! without an MMU, brk cannot grow (C libraries fall back to mmap), mmap
//! never honours an address hint, and munmap takes whole mappings.

use alloc::vec::Vec;
use sbf::vm::{Perm, VmSpace, PAGE_SIZE};
use sunbeam_kernel::vfs::errno::*;

/// Stack for programs that do not ask for a size (PT_GNU_STACK p_memsz).
pub const STACK_SIZE: usize = 32 << 10;
pub const STACK_MAX: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
pub struct Vma {
    pub start: usize,
    pub end: usize,
    pub perm: Perm,
}

#[derive(Clone)]
pub struct Mm {
    pub vmas: Vec<Vma>,
    /// Signal return trampoline inside the image region.
    pub sigtramp: usize,
}

pub fn page_up(x: usize) -> usize {
    (x + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

pub fn page_down(x: usize) -> usize {
    x & !(PAGE_SIZE - 1)
}

impl Mm {
    pub fn new(sigtramp: usize) -> Mm {
        Mm { vmas: Vec::new(), sigtramp }
    }

    pub fn add(&mut self, start: usize, end: usize, perm: Perm) {
        if end > start {
            self.vmas.push(Vma { start, end, perm });
        }
    }

    /// No demand paging: every valid address is already backed.
    pub fn fault(&mut self, _space: &mut VmSpace, _addr: usize, _write: bool) -> bool {
        false
    }

    /// The break never moves (there is nothing to grow into).
    pub fn brk(&mut self, _space: &mut VmSpace, _new: usize) -> usize {
        0
    }

    /// A fresh region for mmap; the address hint is ignored, MAP_FIXED
    /// cannot be honoured.
    pub fn map(&mut self, space: &mut VmSpace, len: usize, perm: Perm, fixed: bool) -> Result<usize, Errno> {
        if fixed {
            return Err(EINVAL);
        }
        let len = page_up(len);
        // Regions stay writable to the kernel copy below; PMP gets `perm`.
        let at = space.alloc(len, Perm { write: true, exec: perm.exec }).map_err(|_| ENOMEM)?;
        self.add(at, at + len, perm);
        Ok(at)
    }

    /// Unmaps a whole mapping made by `map`.
    pub fn unmap(&mut self, space: &mut VmSpace, start: usize) -> Result<(), Errno> {
        let i = self.vmas.iter().position(|v| v.start == start).ok_or(EINVAL)?;
        space.free(start).map_err(|_| EINVAL)?;
        self.vmas.remove(i);
        Ok(())
    }

    /// Records new permissions for whole mappings (the protection unit
    /// works per region).
    pub fn protect(&mut self, space: &mut VmSpace, start: usize, end: usize, perm: Perm) -> Result<(), Errno> {
        let mut found = false;
        for v in self.vmas.iter_mut().filter(|v| v.start < end && start < v.end) {
            v.perm = perm;
            found = true;
        }
        if !found {
            return Err(ENOMEM);
        }
        space.protect(start, end - start, perm).map_err(|_| ENOMEM)
    }
}
