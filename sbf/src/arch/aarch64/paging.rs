//! AArch64 stage-1 page tables for user address spaces (TTBR0, TRUSTED).
//! 4 KiB granule, 39-bit VAs: level 1 (1 GiB) -> level 2 (2 MiB) -> level 3.
//! The kernel lives in TTBR1 and is never mapped here.
//! Planned: SPARK encoder proven against the page-table spec (HW-2).

use crate::mem::phys_to_virt;
use core::arch::asm;

pub(crate) const PAGE: usize = 4096;
pub(crate) const USER_TOP: usize = 1 << 39;

const VALID: u64 = 1;
const TABLE: u64 = 1 << 1; // also "page" at level 3
const ATTR_NORMAL: u64 = 1 << 2; // MAIR index 1
const AP_EL0: u64 = 1 << 6; // EL0 access
const AP_RO: u64 = 1 << 7; // read-only
const SH_INNER: u64 = 3 << 8;
const AF: u64 = 1 << 10;
const NG: u64 = 1 << 11;
const PXN: u64 = 1 << 53; // the kernel never executes user pages
const UXN: u64 = 1 << 54;
const ADDR: u64 = 0x0000_FFFF_FFFF_F000;

/// Device registers: MAIR attribute 0 (Device-nGnRnE), not shareable.
pub(crate) fn device_flags(f: u64) -> u64 {
    f & !(ATTR_NORMAL | SH_INNER)
}

/// Normal memory, not cached (MAIR attribute 2): DMA buffers shared with
/// devices that do not snoop.
pub(crate) fn uncached_flags(f: u64) -> u64 {
    (f & !(7 << 2)) | (2 << 2)
}

pub(crate) fn leaf_flags(write: bool, exec: bool) -> u64 {
    let mut f = VALID | TABLE | ATTR_NORMAL | AP_EL0 | SH_INNER | AF | NG | PXN;
    if !write {
        f |= AP_RO;
    }
    if !exec {
        f |= UXN;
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
    (va >> (12 + 9 * (3 - level))) & 511
}

/// User roots start empty: the kernel half lives in TTBR1.
///
/// # Safety
/// `_root` must be a zeroed page owned by the caller.
pub(crate) unsafe fn init_root(_root: usize) {}

/// A page becomes executable for user code: write its data back to the
/// point of unification and drop stale instructions. The whole I-cache is
/// invalidated because cores like Qualcomm's Kryo have a virtually indexed
/// one, where invalidating by the kernel's alias of the page misses the
/// lines of the user mapping (as Linux does for non-PIPT I-caches).
fn sync_code(pa: usize) {
    let va = phys_to_virt(pa);
    let mut p = va;
    while p < va + PAGE {
        // SAFETY: cache maintenance on a direct-mapped frame; no data change.
        unsafe { asm!("dc cvau, {}", in(reg) p, options(nostack)) };
        p += 64;
    }
    // SAFETY: barriers and I-cache invalidation have no data effects.
    unsafe { asm!("dsb ish", "ic ialluis", "dsb ish", "isb", options(nostack)) };
}

fn sync_tables() {
    // SAFETY: barrier only; makes table writes visible to the walker.
    unsafe { asm!("dsb ishst", options(nostack, preserves_flags)) };
}

/// # Safety
/// `root` must be owned by the caller; `alloc` must return zeroed pages
/// that live as long as the root.
unsafe fn walk(root: usize, va: usize, alloc: Option<&mut dyn FnMut() -> Option<usize>>) -> Option<&'static mut u64> {
    debug_assert!(va < USER_TOP);
    let mut alloc = alloc;
    let mut t = root;
    for level in 1..3 {
        // SAFETY: t is a table in this hierarchy.
        let e = unsafe { &mut table(t)[index(va, level)] };
        if *e & VALID == 0 {
            let f = alloc.as_mut()?;
            let new = f()?;
            sync_tables();
            *e = new as u64 | VALID | TABLE;
        }
        t = (*e & ADDR) as usize;
    }
    // SAFETY: t is the level-3 table.
    Some(unsafe { &mut table(t)[index(va, 3)] })
}

/// # Safety
/// See [`walk`]; `pa` must be a frame owned by the address space.
pub(crate) unsafe fn map(root: usize, va: usize, pa: usize, flags: u64, alloc: &mut dyn FnMut() -> Option<usize>) -> bool {
    // SAFETY: forwarded to caller.
    match unsafe { walk(root, va, Some(alloc)) } {
        Some(e) => {
            if flags & UXN == 0 {
                sync_code(pa);
            }
            *e = pa as u64 | flags;
            sync_tables();
            true
        }
        None => false,
    }
}

fn flush(root: usize, va: usize) {
    if current() == root {
        // SAFETY: an entry for va in the active space changed; invalidate it
        // for every ASID (we do not use ASIDs).
        unsafe { asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) va >> 12, options(nostack)) };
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
        if *e & VALID != 0 {
            if flags & UXN == 0 && *e & UXN != 0 {
                sync_code((*e & ADDR) as usize);
            }
            *e = (*e & ADDR) | flags;
            flush(root, va);
        }
    }
}

pub(crate) fn current() -> usize {
    let v: usize;
    // SAFETY: reading TTBR0 has no side effects.
    unsafe { asm!("mrs {}, ttbr0_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v & ADDR as usize
}

/// # Safety
/// `root` must be a live user root (or the empty table).
pub(crate) unsafe fn activate(root: usize) {
    if current() != root {
        // SAFETY: forwarded to caller. Without ASIDs, flush on every switch.
        unsafe { asm!("msr ttbr0_el1, {}", "isb", "tlbi vmalle1", "dsb ish", "isb", in(reg) root, options(nostack)) };
    }
}

pub(crate) fn deactivate(root: usize) {
    if current() == root {
        // SAFETY: the empty table is always valid.
        unsafe { activate(super::empty_user_root()) };
    }
}
