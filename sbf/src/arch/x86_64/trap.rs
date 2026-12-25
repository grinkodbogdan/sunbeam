//! Rust side of trap handling (TRUSTED).

use super::{cpu, pic, user};
use crate::trap;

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
    pub(crate) vector: u64,
    pub(crate) error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

const NAMES: [&str; 32] = [
    "divide error", "debug", "NMI", "breakpoint", "overflow", "bound range", "invalid opcode",
    "device not available", "double fault", "coprocessor overrun", "invalid TSS",
    "segment not present", "stack fault", "general protection", "page fault", "reserved",
    "x87 FP", "alignment check", "machine check", "SIMD FP", "virtualization",
    "control protection", "reserved", "reserved", "reserved", "reserved", "reserved",
    "reserved", "hypervisor injection", "VMM communication", "security", "reserved",
];

// SAFETY: unique symbol name, called only by sbf_trap_common in trap.s
// with a pointer to the frame it just pushed.
#[unsafe(no_mangle)]
extern "C" fn sbf_trap(f: &mut TrapFrame) {
    let from_user = f.cs & 3 == 3;
    trap::enter();
    match f.vector {
        32..=47 => {
            let irq = (f.vector - 32) as u8;
            if !pic::is_spurious(irq) {
                if irq == 0 {
                    pic::eoi(0);
                    trap::tick();
                } else {
                    trap::irq(irq as u32);
                    pic::eoi(irq);
                }
            }
            trap::exit();
            if from_user {
                if trap::leave_user() {
                    user::exception(f, user::REASON_INTERRUPTED);
                }
                user::preempt_from_user();
            } else {
                trap::preempt_point(); // may switch tasks; we resume here later
            }
            return;
        }
        v if from_user && v != 2 => {
            // Exception in user mode: hand it to the personality.
            trap::exit();
            user::exception(f, user::REASON_EXCEPTION)
        }
        3 => crate::kprintln!("[sbf] breakpoint at rip={:#x}, resuming", f.rip),
        2 => crate::kprintln!("[sbf] NMI at rip={:#x}", f.rip),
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
    trap::exit();
}

impl TrapFrame {
    pub(crate) fn copy_to_user_regs(&self, r: &mut user::UserRegs) {
        r.gpr = [
            self.rax, self.rbx, self.rcx, self.rdx, self.rsi, self.rdi, self.rbp, self.r8, self.r9, self.r10,
            self.r11, self.r12, self.r13, self.r14, self.r15,
        ];
        r.rip = self.rip;
        r.rsp = self.rsp;
        r.rflags = self.rflags;
    }
}
