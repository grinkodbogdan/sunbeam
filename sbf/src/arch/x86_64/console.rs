//! Early and panic console on COM1 (TRUSTED).
//! The platform description lists COM1 as device 0 (see mod.rs).
//!
//! The early console owns COM1 until the native UART driver (a safe-Rust
//! service) claims the port range; from then on only the panic path
//! touches the device directly. That takeover is recorded in TCB.md.

use super::cpu::{inb, outb};
use core::sync::atomic::{AtomicBool, Ordering};

const COM1: u16 = 0x3F8;
static EARLY: AtomicBool = AtomicBool::new(false);

pub(crate) fn early_init() {
    // SAFETY: nothing else owns COM1 this early in boot.
    unsafe {
        outb(COM1 + 1, 0x00); // no interrupts
        outb(COM1 + 3, 0x80); // DLAB
        outb(COM1, 0x01); // 115200 baud
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03); // 8N1
        outb(COM1 + 2, 0xC7); // FIFO on, cleared
        outb(COM1 + 4, 0x03); // DTR|RTS
    }
    EARLY.store(true, Ordering::Release);
}

fn put(b: u8) {
    // SAFETY: called only while the early console owns COM1, or on the
    // panic path after all other activity has stopped.
    unsafe {
        let mut n = 0;
        while inb(COM1 + 5) & 0x20 == 0 && n < 100_000 {
            n += 1;
        }
        outb(COM1, b);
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
