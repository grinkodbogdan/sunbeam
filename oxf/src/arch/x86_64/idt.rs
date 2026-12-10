//! Interrupt descriptor table (TRUSTED).

use super::gdt::{IST_DOUBLE_FAULT, IST_NMI};
use crate::cell::SyncCell;
use core::arch::asm;

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    off_lo: u16,
    sel: u16,
    ist: u8,
    attr: u8,
    off_mid: u16,
    off_hi: u32,
    _zero: u32,
}

impl Gate {
    const EMPTY: Gate = Gate { off_lo: 0, sel: 0, ist: 0, attr: 0, off_mid: 0, off_hi: 0, _zero: 0 };

    fn interrupt(handler: u64, ist: u8) -> Gate {
        Gate {
            off_lo: handler as u16,
            sel: 0x08,
            ist,
            attr: 0x8E, // present, DPL0, 64-bit interrupt gate (IF cleared on entry)
            off_mid: (handler >> 16) as u16,
            off_hi: (handler >> 32) as u32,
            _zero: 0,
        }
    }
}

#[repr(C, packed)]
struct DescPtr {
    limit: u16,
    base: u64,
}

unsafe extern "C" {
    static oxf_trap_stubs: [u64; 48];
}

static IDT: SyncCell<[Gate; 256]> = SyncCell::new([Gate::EMPTY; 256]);

pub(crate) fn init() {
    // SAFETY: runs once during boot with interrupts disabled; IDT is not yet
    // in use. oxf_trap_stubs is a read-only table emitted by trap.s.
    unsafe {
        let idt = &mut *IDT.get();
        let stubs = &*core::ptr::addr_of!(oxf_trap_stubs);
        for (v, &h) in stubs.iter().enumerate() {
            let ist = match v {
                2 => IST_NMI,
                8 => IST_DOUBLE_FAULT,
                _ => 0, // current (task) stack
            };
            idt[v] = Gate::interrupt(h, ist);
        }
        let ptr = DescPtr { limit: (core::mem::size_of::<[Gate; 256]>() - 1) as u16, base: IDT.get() as u64 };
        asm!("lidt [{}]", in(reg) &ptr, options(readonly, nostack, preserves_flags));
    }
}
