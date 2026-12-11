//! RISC-V Platform-Level Interrupt Controller (TRUSTED). Base address
//! comes from the device tree.

use super::PLIC_CONTEXT;
use core::sync::atomic::{AtomicUsize, Ordering};

static BASE: AtomicUsize = AtomicUsize::new(0);

fn reg(off: usize) -> *mut u32 {
    (BASE.load(Ordering::Relaxed) + off) as *mut u32
}

pub(crate) fn present() -> bool {
    BASE.load(Ordering::Relaxed) != 0
}

pub(crate) fn init() {
    let base = crate::platform::with(|b| b.intc[0]) as usize;
    BASE.store(if base != 0 { crate::mem::phys_to_virt(base) } else { 0 }, Ordering::Relaxed);
    if base != 0 {
        // SAFETY: the PLIC register block from the device tree is owned by
        // SBF; threshold 0 lets every enabled source through.
        unsafe { reg(0x20_0000 + 0x1000 * PLIC_CONTEXT).write_volatile(0) };
    }
}

pub(crate) fn enable(src: u32, on: bool) {
    if !present() {
        return;
    }
    let s = src as usize;
    let en = reg(0x2000 + 0x80 * PLIC_CONTEXT + 4 * (s / 32));
    // SAFETY: PLIC owned by SBF; src < 128 checked by intc::claimable.
    unsafe {
        reg(4 * s).write_volatile(if on { 1 } else { 0 }); // priority
        let v = en.read_volatile();
        en.write_volatile(if on { v | 1 << (s % 32) } else { v & !(1 << (s % 32)) });
    }
}

pub(crate) fn claim() -> Option<u32> {
    // SAFETY: reading the claim register acknowledges one pending source.
    let src = unsafe { reg(0x20_0004 + 0x1000 * PLIC_CONTEXT).read_volatile() };
    (src != 0).then_some(src)
}

pub(crate) fn complete(src: u32) {
    // SAFETY: completing the source we just claimed.
    unsafe { reg(0x20_0004 + 0x1000 * PLIC_CONTEXT).write_volatile(src) };
}
