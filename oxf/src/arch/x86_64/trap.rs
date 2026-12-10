//! Rust side of trap handling (TRUSTED).

use super::{cpu, pic};
use core::sync::atomic::{AtomicU32, Ordering};

/// Must match the push order in trap.s.
#[repr(C)]
#[allow(dead_code)] // most fields are written by the assembly only
pub(crate) struct TrapFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rdi: u64,
    rsi: u64,
    rbp: u64,
    rbx: u64,
    rdx: u64,
    rcx: u64,
    rax: u64,
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

static DEPTH: AtomicU32 = AtomicU32::new(0);

pub(crate) fn in_interrupt() -> bool {
    DEPTH.load(Ordering::Relaxed) != 0
}

const NAMES: [&str; 32] = [
    "divide error", "debug", "NMI", "breakpoint", "overflow", "bound range", "invalid opcode",
    "device not available", "double fault", "coprocessor overrun", "invalid TSS",
    "segment not present", "stack fault", "general protection", "page fault", "reserved",
    "x87 FP", "alignment check", "machine check", "SIMD FP", "virtualization",
    "control protection", "reserved", "reserved", "reserved", "reserved", "reserved",
    "reserved", "hypervisor injection", "VMM communication", "security", "reserved",
];

// SAFETY: unique symbol name, called only by oxf_trap_common in trap.s
// with a pointer to the frame it just pushed.
#[unsafe(no_mangle)]
extern "C" fn oxf_trap(f: &mut TrapFrame) {
    DEPTH.fetch_add(1, Ordering::Relaxed);
    match f.vector {
        32..=47 => {
            let irq = (f.vector - 32) as u8;
            if !pic::is_spurious(irq) {
                if irq == 0 {
                    pic::eoi(0);
                    crate::time::on_tick();
                } else {
                    crate::irq::dispatch(irq);
                    pic::eoi(irq);
                }
            }
        }
        3 => crate::kprintln!("[oxf] breakpoint at rip={:#x}, resuming", f.rip),
        2 => crate::kprintln!("[oxf] NMI at rip={:#x}", f.rip),
        v => {
            let name = NAMES.get(v as usize).copied().unwrap_or("unknown");
            if v == 14 {
                panic!(
                    "CPU exception #{} ({}) addr={:#x} err={:#x} rip={:#x} rsp={:#x}",
                    v, name, cpu::read_cr2(), f.error, f.rip, f.rsp
                );
            }
            panic!("CPU exception #{} ({}) err={:#x} rip={:#x} rsp={:#x}", v, name, f.error, f.rip, f.rsp);
        }
    }
    DEPTH.fetch_sub(1, Ordering::Relaxed);
}
