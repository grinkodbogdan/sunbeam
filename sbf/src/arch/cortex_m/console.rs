//! Early and panic console on the board's CMSDK UART (TRUSTED). Retired
//! when the console service claims the device.

use crate::platform::{DeviceDesc, RegSpace};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static BASE: AtomicUsize = AtomicUsize::new(0);
static EARLY: AtomicBool = AtomicBool::new(false);

pub(crate) fn early_init(d: &DeviceDesc) {
    if let RegSpace::Mmio { base, .. } = d.regs {
        // SAFETY: board UART, owned by the early console until claimed:
        // BAUDDIV, then TX enable.
        unsafe {
            ((base as usize + 0x10) as *mut u32).write_volatile(16);
            ((base as usize + 0x08) as *mut u32).write_volatile(1);
        }
        BASE.store(base as usize, Ordering::Relaxed);
        EARLY.store(true, Ordering::Release);
    }
}

fn put(b: u8) {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: board UART; used only while the early console owns it, or on
    // the panic path after everything stopped.
    unsafe {
        let mut n = 0;
        while ((base + 4) as *const u32).read_volatile() & 1 != 0 && n < 100_000 {
            n += 1;
        }
        (base as *mut u32).write_volatile(b as u32);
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
