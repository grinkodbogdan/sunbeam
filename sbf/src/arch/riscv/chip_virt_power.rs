//! RISC-V power control (TRUSTED): SBI system reset on RV64, the
//! SiFive/QEMU test finisher on RV32 M-mode.

use super::cpu;
use crate::platform::{self, PowerOff};

#[cfg(target_arch = "riscv64")]
pub(crate) fn sbi_call(eid: usize, fid: usize, a0: usize, a1: usize) -> isize {
    let err: isize;
    // SAFETY: SBI calls are defined by the SBI spec; OpenSBI handles them
    // in M-mode and touches no S-mode memory we did not pass.
    unsafe {
        core::arch::asm!("ecall", inlateout("a0") a0 as isize => err, inlateout("a1") a1 => _,
                         in("a6") fid, in("a7") eid, options(nostack));
    }
    err
}

fn finisher(code: u32) {
    if let PowerOff::SifiveTest(base) = platform::with(|b| b.poweroff) {
        // SAFETY: the test finisher MMIO register from the device tree;
        // writing it ends the machine.
        unsafe { (crate::mem::phys_to_virt(base as usize) as *mut u32).write_volatile(code) };
    }
}

pub(crate) fn shutdown() -> ! {
    #[cfg(target_arch = "riscv64")]
    sbi_call(0x5352_5354, 0, 0, 0); // SRST: shutdown, no reason
    finisher(0x5555);
    cpu::halt_forever()
}

pub(crate) fn reset() -> ! {
    #[cfg(target_arch = "riscv64")]
    sbi_call(0x5352_5354, 0, 1, 0); // SRST: cold reboot
    finisher(0x7777);
    cpu::halt_forever()
}

pub(crate) fn panic_exit() -> ! {
    if platform::cmdline_has("qemu_exit") {
        #[cfg(target_arch = "riscv64")]
        sbi_call(0x5352_5354, 0, 0, 1); // SRST: shutdown, system failure
        finisher((1 << 16) | 0x3333);
    }
    cpu::halt_forever()
}
