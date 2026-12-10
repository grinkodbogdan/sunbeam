//! Legacy 8259A PIC (TRUSTED). Phase 0 uses the PIC for simplicity; the
//! x2APIC/IOAPIC path from section 5 replaces it in phase 1.

use super::cpu::{inb, outb};
use core::sync::atomic::{AtomicU16, Ordering};

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

static MASK: AtomicU16 = AtomicU16::new(0xFFFF);

fn write_mask(m: u16) {
    // SAFETY: SBF owns the PIC exclusively.
    unsafe {
        outb(PIC1_DATA, m as u8);
        outb(PIC2_DATA, (m >> 8) as u8);
    }
}

pub(crate) fn init() {
    // SAFETY: SBF owns the PIC; standard ICW1-4 sequence remapping IRQ
    // 0-15 to vectors 32-47, away from CPU exception vectors.
    unsafe {
        outb(PIC1_CMD, 0x11);
        outb(PIC2_CMD, 0x11);
        outb(PIC1_DATA, 32);
        outb(PIC2_DATA, 40);
        outb(PIC1_DATA, 4);
        outb(PIC2_DATA, 2);
        outb(PIC1_DATA, 0x01);
        outb(PIC2_DATA, 0x01);
    }
    // timer (0) and cascade (2) only
    MASK.store(!((1 << 0) | (1 << 2)), Ordering::Relaxed);
    write_mask(MASK.load(Ordering::Relaxed));
}

pub(crate) fn unmask(irq: u8) {
    let m = MASK.fetch_and(!(1u16 << irq), Ordering::Relaxed) & !(1u16 << irq);
    write_mask(m);
}

pub(crate) fn mask(irq: u8) {
    let m = MASK.fetch_or(1u16 << irq, Ordering::Relaxed) | (1u16 << irq);
    write_mask(m);
}

pub(crate) fn eoi(irq: u8) {
    // SAFETY: SBF owns the PIC.
    unsafe {
        if irq >= 8 {
            outb(PIC2_CMD, 0x20);
        }
        outb(PIC1_CMD, 0x20);
    }
}

/// IRQ 7/15 can fire spuriously; the in-service register tells.
pub(crate) fn is_spurious(irq: u8) -> bool {
    if irq != 7 && irq != 15 {
        return false;
    }
    let (cmd, bit) = if irq == 7 { (PIC1_CMD, 7) } else { (PIC2_CMD, 7) };
    // SAFETY: OCW3 read of ISR; SBF owns the PIC.
    let isr = unsafe {
        outb(cmd, 0x0B);
        inb(cmd)
    };
    if isr & (1 << bit) == 0 {
        if irq == 15 {
            // master still saw the cascade interrupt
            // SAFETY: SBF owns the PIC.
            unsafe { outb(PIC1_CMD, 0x20) };
        }
        return true;
    }
    false
}
