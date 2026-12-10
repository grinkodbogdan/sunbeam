//! Early and panic console on the first 16550 UART in the device tree
//! (TRUSTED). Retired when the console service claims the device.

use crate::platform::{DeviceDesc, RegSpace};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static BASE: AtomicUsize = AtomicUsize::new(0);
static SHIFT: AtomicUsize = AtomicUsize::new(0);
static EARLY: AtomicBool = AtomicBool::new(false);

pub(crate) fn early_init(d: &DeviceDesc) {
    if let RegSpace::Mmio { base, .. } = d.regs {
        BASE.store(base as usize, Ordering::Relaxed);
        SHIFT.store(d.reg_shift as usize, Ordering::Relaxed);
        EARLY.store(true, Ordering::Release);
    }
}

fn put(b: u8) {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let sh = SHIFT.load(Ordering::Relaxed);
    // SAFETY: the UART MMIO block from the device tree; used only while the
    // early console owns it, or on the panic path after everything stopped.
    unsafe {
        let mut n = 0;
        while ((base + (5 << sh)) as *const u8).read_volatile() & 0x20 == 0 && n < 100_000 {
            n += 1;
        }
        (base as *mut u8).write_volatile(b);
    }
}

fn write_raw(bytes: &[u8]) {
    for &b in bytes {
        if b == b'\n' {
            put(b'\r');
        }
        put(b);
    }
}

pub(crate) fn early_write(bytes: &[u8]) {
    if EARLY.load(Ordering::Acquire) {
        write_raw(bytes);
    }
}

pub(crate) fn retire_early() {
    EARLY.store(false, Ordering::Release);
}

pub(crate) fn panic_write(bytes: &[u8]) {
    write_raw(bytes);
}
