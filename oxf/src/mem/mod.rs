//! Physical memory and the kernel heap.
//!
//! The kernel runs on an identity map (MMU-class targets) or on physical
//! addresses (MCUs), so a physical address below `arch::MAX_PHYS` is also
//! a valid kernel pointer. `VmSpace` and per-process page tables arrive
//! with the Linux personality.

pub mod frame;
pub mod heap;

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Physical RAM range `[start, end)` occupied by the kernel (data, bss,
/// stacks; on MMU-class targets also the code).
pub fn kernel_image() -> (usize, usize) {
    // Linker-script symbols: only their addresses are taken (no read).
    (core::ptr::addr_of!(__kernel_start) as usize, core::ptr::addr_of!(__kernel_end) as usize)
}

/// Kernel pointer for a physical address (inside the direct map).
#[inline]
pub(crate) fn phys_to_virt(pa: usize) -> usize {
    pa + crate::arch::PHYS_OFFSET
}

pub(crate) fn init() {
    frame::init();
}
