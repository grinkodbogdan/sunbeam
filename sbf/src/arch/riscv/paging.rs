//! RISC-V Sv39 page tables for user address spaces (RV64, TRUSTED).
//! 4 KiB pages, 39-bit VAs: level 2 (1 GiB) -> level 1 (2 MiB) -> level 0.
//!
//! Only the lower half (root entries 0..256) is edited here. The kernel
//! half (gigapages of the direct map, global, never user-accessible) is
//! copied from the boot root into every new root. All table memory is
//! reached through the direct map. No ASIDs: switching roots flushes.
//! Planned: SPARK encoder proven against the page-table spec (HW-2).

use crate::mem::phys_to_virt;
use core::arch::asm;

pub(crate) const PAGE: usize = 4096;
/// Lower half of Sv39.
pub(crate) const USER_TOP: usize = 1 << 38;

const V: u64 = 1;
const R: u64 = 1 << 1;
const W: u64 = 1 << 2;
const X: u64 = 1 << 3;
const U: u64 = 1 << 4;
const A: u64 = 1 << 6;
const D: u64 = 1 << 7;
/// PPN field: bits 10..54.
const PPN: u64 = ((1 << 44) - 1) << 10;
const SATP_SV39: usize = 8 << 60;

fn pte_addr(e: u64) -> usize {
    (((e & PPN) >> 10) << 12) as usize
}

fn pte(pa: usize, flags: u64) -> u64 {
    ((pa as u64 >> 12) << 10) | flags
}

/// User leaf: always readable (Sv39 has no write-only or execute-only use
/// here), A and D preset so the hardware never needs to update them.
/// Device registers: Sv39 has no memory types without Svpbmt; the
/// platform's physical memory attributes make device ranges uncached.
/// Uncached normal memory for DMA buffers: these CPUs snoop device
/// accesses, so ordinary cached memory is coherent already.
pub(crate) fn uncached_flags(f: u64) -> u64 {
    f
}

pub(crate) fn device_flags(f: u64) -> u64 {
    f
}

pub(crate) fn leaf_flags(write: bool, exec: bool) -> u64 {
    let mut f = V | R | U | A | D;
    if write {
        f |= W;
    }
    if exec {
        f |= X;
    }
    f
}

/// # Safety
/// `pa` must be the physical address of a page table owned by the caller.
unsafe fn table(pa: usize) -> &'static mut [u64; 512] {
    // SAFETY: forwarded to caller; tables are page-aligned, direct-mapped.
    unsafe { &mut *(phys_to_virt(pa) as *mut [u64; 512]) }
}

fn index(va: usize, level: u32) -> usize {
    (va >> (12 + 9 * level)) & 511
}

/// Copies the kernel half of the boot root into a fresh root.
///
/// # Safety
/// `new_root` must be a zeroed page owned by the caller.
pub(crate) unsafe fn init_root(new_root: usize) {
    // SAFETY: both tables are valid; the boot root is never freed and its
    // kernel half never changes after boot.
    unsafe {
        let k = table(super::kernel_root());
        let n = table(new_root);
        n[256..].copy_from_slice(&k[256..]);
    }
}

/// Walks to the leaf entry for `va`, creating tables with `alloc`.
///
/// # Safety
/// `root` must be a root owned by the caller; `alloc` must return zeroed
/// pages the caller will keep alive as long as the root.
unsafe fn walk(root: usize, va: usize, alloc: Option<&mut dyn FnMut() -> Option<usize>>) -> Option<&'static mut u64> {
    debug_assert!(va < USER_TOP);
    let mut alloc = alloc;
    let mut t = root;
    for level in (1..3).rev() {
        // SAFETY: t is a table in this hierarchy.
        let e = unsafe { &mut table(t)[index(va, level)] };
        if *e & V == 0 {
            let f = alloc.as_mut()?;
            let new = f()?;
            *e = pte(new, V); // pointer to the next level: R = W = X = 0
        }
        t = pte_addr(*e);
    }
    // SAFETY: t is the level-0 table.
    Some(unsafe { &mut table(t)[index(va, 0)] })
}

fn flush(root: usize, va: usize) {
    if current() == root {
        // SAFETY: an entry for va in the active space changed. Also needed
        // after invalid -> valid: Sv39 may cache invalid entries.
        unsafe { asm!("sfence.vma {}, zero", in(reg) va, options(nostack)) };
    }
}

/// # Safety
/// See [`walk`]; `pa` must be a frame owned by the address space.
pub(crate) unsafe fn map(root: usize, va: usize, pa: usize, flags: u64, alloc: &mut dyn FnMut() -> Option<usize>) -> bool {
    // SAFETY: forwarded to caller.
    match unsafe { walk(root, va, Some(alloc)) } {
        Some(e) => {
            *e = pte(pa, flags);
            flush(root, va);
            true
        }
        None => false,
    }
}

/// # Safety
/// See [`walk`].
pub(crate) unsafe fn unmap(root: usize, va: usize) {
    // SAFETY: forwarded to caller.
    if let Some(e) = unsafe { walk(root, va, None) } {
        *e = 0;
        flush(root, va);
    }
}

/// # Safety
/// See [`walk`].
pub(crate) unsafe fn set_flags(root: usize, va: usize, flags: u64) {
    // SAFETY: forwarded to caller.
    if let Some(e) = unsafe { walk(root, va, None) } {
        if *e & V != 0 {
            *e = (*e & PPN) | flags;
            flush(root, va);
        }
    }
}

/// Whether `va` has a valid leaf in `root` (to classify page faults).
///
/// # Safety
/// `root` must be a live root.
pub(crate) unsafe fn mapped(root: usize, va: usize) -> bool {
    if va >= USER_TOP {
        return false;
    }
    // SAFETY: forwarded to caller; a lookup without alloc changes nothing.
    unsafe { walk(root, va, None) }.is_some_and(|e| *e & V != 0)
}

pub(crate) fn current() -> usize {
    let v: usize;
    // SAFETY: reading satp has no side effects.
    unsafe { asm!("csrr {}, satp", out(reg) v, options(nomem, nostack, preserves_flags)) };
    (v & ((1 << 44) - 1)) << 12
}

/// # Safety
/// `root` must be a live user root (or the kernel root).
pub(crate) unsafe fn activate(root: usize) {
    if current() != root {
        // SAFETY: forwarded to caller. Every root shares the kernel half, so
        // the kernel keeps running; without ASIDs, flush everything.
        unsafe { asm!("csrw satp, {}", "sfence.vma", in(reg) SATP_SV39 | (root >> 12), options(nostack)) };
    }
}

pub(crate) fn deactivate(root: usize) {
    if current() == root {
        // SAFETY: the kernel root is always valid and maps no user memory.
        unsafe { activate(super::kernel_root()) };
    }
}
