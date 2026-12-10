//! Physical memory and the kernel heap.
//!
//! Phase 0 runs identity-mapped (boot.s maps the first 1 GiB with 2 MiB
//! pages), so a physical address is also a valid kernel pointer. `VmSpace`
//! and per-process page tables arrive with the Linux personality.

pub mod frame;
pub mod heap;

/// Highest physical address OXF will manage (identity map limit).
pub(crate) const MAX_PHYS: u64 = 1 << 30;

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Physical range `[start, end)` occupied by the kernel image (incl. .bss).
pub fn kernel_image() -> (usize, usize) {
    // Linker-script symbols: only their addresses are taken (no read).
    (core::ptr::addr_of!(__kernel_start) as usize, core::ptr::addr_of!(__kernel_end) as usize)
}

pub(crate) fn init() {
    frame::init();
    heap::init();
}
