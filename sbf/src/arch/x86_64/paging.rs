//! x86-64 4-level page tables for user address spaces (TRUSTED).
//! Planned: SPARK encoder proven against the page-table spec (HW-2).
//!
//! Only the lower half (PML4 entries 0..256) is edited here; the kernel
//! half is shared with the boot tables. All table memory is reached
//! through the direct map.

use crate::mem::phys_to_virt;

pub(crate) const PAGE: usize = 4096;
pub(crate) const USER_TOP: usize = 0x0000_8000_0000_0000;

const P: u64 = 1;
const W: u64 = 1 << 1;
const U: u64 = 1 << 2;
const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

unsafe extern "C" {
    static sbf_boot_nx: u32;
}

fn nx_supported() -> bool {
    // SAFETY: written once by boot.s before paging; read-only afterwards.
    unsafe { core::ptr::read_volatile(phys_to_virt(core::ptr::addr_of!(sbf_boot_nx) as usize) as *const u32) != 0 }
}

/// Device registers: uncached (PCD | PWT).
/// Uncached normal memory for DMA buffers: these CPUs snoop device
/// accesses, so ordinary cached memory is coherent already.
pub(crate) fn uncached_flags(f: u64) -> u64 {
    f
}

pub(crate) fn device_flags(f: u64) -> u64 {
    f | (1 << 4) | (1 << 3)
}

pub(crate) fn leaf_flags(write: bool, exec: bool) -> u64 {
    let mut f = P | U;
    if write {
        f |= W;
    }
    if !exec && nx_supported() {
        f |= NX;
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

/// Copies the kernel half of the kernel root into a fresh root.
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

/// Walks to the leaf entry for `va`, creating tables with `alloc`.
///
/// # Safety
/// `root` must be a root owned by the caller; `alloc` must return zeroed
/// pages the caller will keep alive as long as the root.
unsafe fn walk(root: usize, va: usize, alloc: Option<&mut dyn FnMut() -> Option<usize>>) -> Option<&'static mut u64> {
    debug_assert!(va < USER_TOP);
    let mut alloc = alloc;
    let mut t = root;
    for level in (1..4).rev() {
        // SAFETY: t is a table in this hierarchy.
        let e = unsafe { &mut table(t)[index(va, level)] };
        if *e & P == 0 {
            let f = alloc.as_mut()?;
            let new = f()?;
            *e = new as u64 | P | W | U;
        }
        t = (*e & ADDR) as usize;
    }
    // SAFETY: t is the leaf table.
    Some(unsafe { &mut table(t)[index(va, 0)] })
}

/// # Safety
/// See [`walk`]; `pa` must be a frame owned by the address space.
pub(crate) unsafe fn map(root: usize, va: usize, pa: usize, flags: u64, alloc: &mut dyn FnMut() -> Option<usize>) -> bool {
    // SAFETY: forwarded to caller.
    match unsafe { walk(root, va, Some(alloc)) } {
        Some(e) => {
            *e = pa as u64 | flags;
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
        if *e & P != 0 {
            *e = (*e & ADDR) | flags;
            flush(root, va);
        }
    }
}

fn flush(root: usize, va: usize) {
    if super::cpu::read_cr3() == root {
        // SAFETY: an entry for va in the active space just changed.
        unsafe { super::cpu::invlpg(va) };
    }
}

/// Makes `root` the active address space (no-op if it already is).
///
/// # Safety
/// `root` must be a valid root created with `init_root` (or the kernel root).
pub(crate) unsafe fn activate(root: usize) {
    if super::cpu::read_cr3() != root {
        // SAFETY: forwarded to caller.
        unsafe { super::cpu::write_cr3(root) };
    }
}

/// Switches to the kernel root if `root` is active (before freeing it).
pub(crate) fn deactivate(root: usize) {
    if super::cpu::read_cr3() == root {
        // SAFETY: the kernel root is always valid.
        unsafe { super::cpu::write_cr3(super::kernel_root()) };
    }
}
