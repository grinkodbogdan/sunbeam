//! RISC-V Sv39 page tables (TRUSTED). 4 KiB pages, 39-bit VAs: level 2
//! (1 GiB) -> level 1 (2 MiB) -> level 0. User roots share the kernel half
//! (entries 256-511) with the boot root; the lower half is per process.
//! Planned: SPARK encoder proven against the page-table spec (HW-2).

use crate::mem::phys_to_virt;
use core::arch::asm;

pub(crate) const PAGE: usize = 4096;
pub(crate) const USER_TOP: usize = 1 << 38;

const V: u64 = 1;
const R: u64 = 1 << 1;
const W: u64 = 1 << 2;
const X: u64 = 1 << 3;
const U: u64 = 1 << 4;
const A: u64 = 1 << 6;
const D: u64 = 1 << 7;
const PPN: u64 = ((1 << 44) - 1) << 10;
const SATP_SV39: usize = 8 << 60;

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

fn pte(pa: usize) -> u64 {
    (pa as u64 >> 12) << 10
}

fn pa_of(e: u64) -> usize {
    (((e & PPN) >> 10) << 12) as usize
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

/// Copies the kernel half into a new root.
///
/// # Safety
/// `new_root` must be a zeroed page owned by the caller.
pub(crate) unsafe fn init_root(new_root: usize) {
    // SAFETY: both tables are valid; the kernel root is never freed.
    unsafe {
        let k = table(super::kernel_root());
        let n = table(new_root);
        n[256..].copy_from_slice(&k[256..]);
    }
}

/// # Safety
/// `root` must be owned by the caller; `alloc` must return zeroed pages
/// that live as long as the root.
unsafe fn walk(root: usize, va: usize, alloc: Option<&mut dyn FnMut() -> Option<usize>>) -> Option<&'static mut u64> {
    debug_assert!(va < USER_TOP);
    let mut alloc = alloc;
    let mut t = root;
    for level in [2, 1] {
        // SAFETY: t is a table in this hierarchy.
        let e = unsafe { &mut table(t)[index(va, level)] };
        if *e & V == 0 {
            let f = alloc.as_mut()?;
            *e = pte(f()?) | V;
        }
        t = pa_of(*e);
    }
    // SAFETY: t is the level-0 table.
    Some(unsafe { &mut table(t)[index(va, 0)] })
}

/// # Safety
/// See [`walk`]; `pa` must be a frame owned by the address space.
pub(crate) unsafe fn map(root: usize, va: usize, pa: usize, flags: u64, alloc: &mut dyn FnMut() -> Option<usize>) -> bool {
    // SAFETY: forwarded to caller.
    match unsafe { walk(root, va, Some(alloc)) } {
        Some(e) => {
            *e = pte(pa) | flags;
            flush(root, va);
            true
        }
        None => false,
    }
}

fn flush(root: usize, va: usize) {
    if current() == root {
        // SAFETY: an entry for va in the active space changed.
        unsafe { asm!("sfence.vma {}, zero", in(reg) va, options(nostack)) };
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

pub(crate) fn current() -> usize {
    let v: usize;
    // SAFETY: reading satp has no side effects.
    unsafe { asm!("csrr {}, satp", out(reg) v, options(nomem, nostack, preserves_flags)) };
    (v & ((1 << 44) - 1)) << 12
}

/// # Safety
/// `root` must be a live root whose kernel half matches the boot root.
pub(crate) unsafe fn activate(root: usize) {
    if current() != root {
        // SAFETY: forwarded to caller; without ASIDs, flush on every switch.
        unsafe { asm!("csrw satp, {}", "sfence.vma", in(reg) SATP_SV39 | (root >> 12), options(nostack)) };
    }
}

pub(crate) fn deactivate(root: usize) {
    if current() == root {
        // SAFETY: the kernel root is always valid.
        unsafe { activate(super::kernel_root()) };
    }
}

/// Drops the boot identity gigapage (only the direct map stays).
pub(crate) fn drop_identity(kernel_phys: usize) {
    // SAFETY: we run in the direct map; the identity entry is unused now.
    unsafe {
        table(super::kernel_root())[index(kernel_phys, 2)] = 0;
        asm!("sfence.vma", options(nostack));
    }
}
