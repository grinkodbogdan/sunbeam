//! Early and panic console (TRUSTED): a polled UART chosen by the chip
//! code (16550 on QEMU virt, ESP UART0 on ESP32-C3). Retired when the
//! console service claims the device.

use crate::platform::{DeviceDesc, RegSpace};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static BASE: AtomicUsize = AtomicUsize::new(0);
static SHIFT: AtomicUsize = AtomicUsize::new(0);
static KIND: AtomicUsize = AtomicUsize::new(0);
static EARLY: AtomicBool = AtomicBool::new(false);

const NS16550: usize = 0;
#[allow(dead_code)]
const ESP_UART: usize = 1;

fn set(d: &DeviceDesc, kind: usize) {
    if let RegSpace::Mmio { base, .. } = d.regs {
        BASE.store(crate::mem::phys_to_virt(base as usize), Ordering::Relaxed);
        SHIFT.store(d.reg_shift as usize, Ordering::Relaxed);
        KIND.store(kind, Ordering::Relaxed);
        EARLY.store(true, Ordering::Release);
    }
}

#[allow(dead_code)]
pub(crate) fn early_init_16550(d: &DeviceDesc) {
    set(d, NS16550)
}

#[allow(dead_code)]
pub(crate) fn early_init_esp(d: &DeviceDesc) {
    set(d, ESP_UART)
}

fn put(b: u8) {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let sh = SHIFT.load(Ordering::Relaxed);
    // SAFETY: the UART MMIO block from the platform description; used only
    // while the early console owns it, or on the panic path after
    // everything else stopped.
    unsafe {
        let mut n = 0;
        if KIND.load(Ordering::Relaxed) == NS16550 {
            while ((base + (5 << sh)) as *const u8).read_volatile() & 0x20 == 0 && n < 100_000 {
                n += 1;
            }
            (base as *mut u8).write_volatile(b);
        } else {
            // ESP UART: STATUS.TXFIFO_CNT (bits 16..26) < 128 means room.
            while ((base + 0x1C) as *const u32).read_volatile() >> 16 & 0x3FF >= 126 && n < 100_000 {
                n += 1;
            }
            (base as *mut u32).write_volatile(b as u32);
        }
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
